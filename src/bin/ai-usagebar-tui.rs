//! Interactive TUI — one tab per enabled vendor.
//!
//! Controls:
//!   Tab / l / →   next tab
//!   Shift+Tab / h / ←   prev tab
//!   r   refresh active tab
//!   R   refresh all tabs
//!   q / Esc / Ctrl-C   quit

use std::collections::HashMap;
use std::io;
use std::time::Duration;

use ai_usagebar::anthropic::creds::KeychainAccess;
use ai_usagebar::config::Config;
use ai_usagebar::tui::app::{App, REFRESH_INTERVAL, TabState, refresh_one};
use ai_usagebar::tui::view::draw;
use ai_usagebar::vendor::VendorId;
use jiff::Timestamp;
use ratatui::Terminal;
use ratatui::backend::CrosstermBackend;
use ratatui::crossterm::event::{
    self, DisableMouseCapture, EnableMouseCapture, Event, KeyCode, KeyEventKind, KeyModifiers,
};
use ratatui::crossterm::execute;
use ratatui::crossterm::terminal::{
    EnterAlternateScreen, LeaveAlternateScreen, disable_raw_mode, enable_raw_mode,
};
use reqwest::Client;
use tokio::sync::mpsc;

#[tokio::main(flavor = "current_thread")]
async fn main() {
    if let Err(e) = run().await {
        eprintln!("ai-usagebar-tui: {e}");
        std::process::exit(1);
    }
}

async fn run() -> io::Result<()> {
    let mut config = Config::load().map_err(io::Error::other)?;
    let vendors = config.enabled_vendors();
    if vendors.is_empty() {
        eprintln!(
            "No vendors are enabled in {}. Exiting.",
            ai_usagebar::config::config_path_hint()
        );
        return Ok(());
    }

    let client = ai_usagebar::http::client().map_err(io::Error::other)?;

    let mut app = App::new_with_primary(vendors, config.ui.primary);

    enable_raw_mode()?;
    let mut stdout = io::stdout();
    execute!(stdout, EnterAlternateScreen, EnableMouseCapture)?;
    let backend = CrosstermBackend::new(stdout);
    let mut terminal = Terminal::new(backend)?;

    let res = event_loop(&mut terminal, &mut app, &client, &mut config).await;

    disable_raw_mode()?;
    execute!(
        terminal.backend_mut(),
        LeaveAlternateScreen,
        DisableMouseCapture
    )?;
    terminal.show_cursor()?;
    res
}

async fn event_loop<B: ratatui::backend::Backend>(
    terminal: &mut Terminal<B>,
    app: &mut App,
    client: &Client,
    config: &mut Config,
) -> io::Result<()>
where
    io::Error: From<B::Error>,
{
    // Kick off initial fetches for every vendor in parallel.
    let (tx, mut rx) = mpsc::unbounded_channel();
    let mut polls = Polls {
        tx,
        pending: HashMap::new(),
    };
    polls.refresh(app, client, config, None)?;

    let mut tick = tokio::time::interval(REFRESH_INTERVAL);
    tick.tick().await; // consume the immediate tick.

    loop {
        terminal.draw(|f| draw(f, app))?;

        tokio::select! {
            biased;
            // Snapshot results from background tasks.
            Some((vendor, state)) = rx.recv() => {
                let next = Config::load().map_err(io::Error::other)?;
                if polls.switch_config(app, config, next)? {
                    polls.pending.remove(&vendor);
                    polls.start(app, client, config, None, KeychainAccess::Silent);
                } else if polls.accept(app, vendor, state) {
                    polls.start(app, client, config, Some(vendor), KeychainAccess::Silent);
                }
            }
            // Periodic auto-refresh of all tabs.
            _ = tick.tick() => {
                polls.refresh(app, client, config, None)?;
            }
            // Keyboard events. Poll with a small budget so the select wakes
            // up promptly when nothing else is going on.
            res = tokio::task::spawn_blocking(|| event::poll(Duration::from_millis(150))) => {
                let polled = res.unwrap_or(Ok(false)).unwrap_or(false);
                if polled
                    && let Ok(Event::Key(k)) = event::read()
                {
                    // On Windows Terminal (and terminals advertising the
                    // Kitty keyboard protocol) crossterm reports key Repeat
                    // (auto-repeat while held) and Release events in addition
                    // to Press. Acting on anything but Press makes one tap
                    // move several tabs and holding a key fly through them.
                    // Treat each *press* as exactly one action; ignore
                    // Repeat and Release entirely.
                    if k.kind != KeyEventKind::Press {
                        continue;
                    }
                    // Settings overlay consumes all keys when open.
                    if let Some(s) = app.settings.as_mut() {
                        use ai_usagebar::tui::settings::{Action as SAction, handle_key as shandle};
                        match shandle(s, k.code, k.modifiers) {
                            SAction::Continue => {}
                            SAction::Close => app.settings = None,
                            SAction::SavedAndClose => {
                                app.settings = None;
                                polls.refresh(app, client, config, None)?;
                                app.select_primary(config.ui.primary);
                            }
                        }
                        continue;
                    }
                    // Normal key handling (settings closed).
                    if matches!(k.code, KeyCode::Char('s')) {
                        let cfg = ai_usagebar::config::Config::load().map_err(io::Error::other)?;
                        app.settings = Some(
                            ai_usagebar::tui::settings::SettingsState::from_config(&cfg),
                        );
                        continue;
                    }
                    if handle_key(app, k.code, k.modifiers) {
                        return Ok(());
                    }
                    // Refresh-on-key handling.
                    if matches!(k.code, KeyCode::Char('r'))
                        && let Some(v) = app.active_vendor()
                    {
                        polls.refresh(app, client, config, Some(v))?;
                    }
                    if matches!(k.code, KeyCode::Char('R')) {
                        polls.refresh(app, client, config, None)?;
                    }
                }
            }
        }

        if app.quit {
            return Ok(());
        }
    }
}

#[derive(Clone, Copy, PartialEq)]
enum Pending {
    Current,
    Superseded,
}

struct Polls {
    tx: mpsc::UnboundedSender<(VendorId, TabState)>,
    pending: HashMap<VendorId, Pending>,
}

impl Polls {
    fn refresh(
        &mut self,
        app: &mut App,
        client: &Client,
        config: &mut Config,
        only: Option<VendorId>,
    ) -> io::Result<()> {
        let next = Config::load().map_err(io::Error::other)?;
        let changed = self.switch_config(app, config, next)?;
        // Only lowercase r on the selected Claude tab is an explicit request.
        let keychain = if !changed && only == Some(VendorId::Anthropic) {
            KeychainAccess::Authorize
        } else {
            KeychainAccess::Silent
        };
        self.start(
            app,
            client,
            config,
            if changed { None } else { only },
            keychain,
        );
        Ok(())
    }

    fn switch_config(
        &mut self,
        app: &mut App,
        config: &mut Config,
        next: Config,
    ) -> io::Result<bool> {
        if *config == next {
            return Ok(false);
        }
        let vendors = next.enabled_vendors();
        if vendors.is_empty() {
            return Err(io::Error::other("No vendors enabled"));
        }
        let selected = app.active_vendor();
        app.vendors = vendors;
        app.tabs = vec![TabState::Loading; app.vendors.len()];
        app.active = 0;
        app.select_primary(selected);
        self.pending
            .values_mut()
            .for_each(|entry| *entry = Pending::Superseded);
        *config = next;
        Ok(true)
    }

    // Only one request per vendor can hold or wait on the fetch lock. Let a
    // superseded request finish before trying again with the new credentials.
    fn start(
        &mut self,
        app: &mut App,
        client: &Client,
        config: &Config,
        only: Option<VendorId>,
        keychain: KeychainAccess,
    ) {
        for (idx, &vendor) in app.vendors.iter().enumerate() {
            if only.is_some_and(|v| v != vendor) || self.pending.contains_key(&vendor) {
                continue;
            }
            self.pending.insert(vendor, Pending::Current);
            let tx = self.tx.clone();
            let client = client.clone();
            let cfg = config.clone();
            app.tabs[idx] = TabState::Loading;
            tokio::spawn(async move {
                let state = refresh_one(&client, &cfg, vendor, keychain).await;
                let _ = tx.send((vendor, state));
            });
        }
    }

    /// Return true if a new request is needed for this vendor.
    fn accept(&mut self, app: &mut App, vendor: VendorId, state: TabState) -> bool {
        let pending = self.pending.remove(&vendor);
        let Some(idx) = app.vendors.iter().position(|v| *v == vendor) else {
            return false;
        };
        if pending == Some(Pending::Current) {
            app.tabs[idx] = state;
            app.last_refresh = Timestamp::now();
        }
        pending == Some(Pending::Superseded)
    }
}

fn handle_key(app: &mut App, code: KeyCode, mods: KeyModifiers) -> bool {
    match code {
        KeyCode::Char('q') | KeyCode::Esc => {
            app.quit = true;
            true
        }
        KeyCode::Char('c') if mods.contains(KeyModifiers::CONTROL) => {
            app.quit = true;
            true
        }
        KeyCode::Tab | KeyCode::Char('l') | KeyCode::Right => {
            app.next_tab();
            false
        }
        KeyCode::BackTab | KeyCode::Char('h') | KeyCode::Left => {
            app.prev_tab();
            false
        }
        _ => false,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use ai_usagebar::theme::Theme;

    #[test]
    fn reloading_config_rejects_old_results_and_removed_vendors() {
        let mut config = Config::default();
        let mut app = App::with_theme(config.enabled_vendors(), Theme::default());
        let (tx, _rx) = mpsc::unbounded_channel();
        let mut polls = Polls {
            tx,
            pending: HashMap::from([
                (VendorId::Openai, Pending::Current),
                (VendorId::Anthropic, Pending::Current),
            ]),
        };
        let mut next = config.clone();
        next.anthropic.enabled = false;
        next.openai.codex_auth_path = Some("fixture.json".into());
        assert!(polls.switch_config(&mut app, &mut config, next).unwrap());
        assert!(!app.vendors.contains(&VendorId::Anthropic));
        assert!(!polls.accept(
            &mut app,
            VendorId::Anthropic,
            TabState::Error("removed".into())
        ));
        assert!(polls.accept(&mut app, VendorId::Openai, TabState::Error("old".into())));
        assert!(app.tabs.iter().all(|tab| matches!(tab, TabState::Loading)));
        polls.pending.insert(VendorId::Openai, Pending::Current);
        assert!(!polls.accept(&mut app, VendorId::Openai, TabState::Error("new".into())));
        assert!(
            app.tabs
                .iter()
                .any(|tab| matches!(tab,TabState::Error(msg) if msg=="new"))
        );
    }
}
