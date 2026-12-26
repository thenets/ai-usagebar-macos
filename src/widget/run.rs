//! The always-exits-0 orchestrator. Dispatches on `--vendor`, fetches a
//! snapshot, renders the right output mode, and prints. Catches every error
//! into a fallback `⚠` JSON / pretty line so Waybar never hides the module.

use std::io::Write;
use std::path::Path;
use std::time::Duration;

use jiff::Timestamp;
use reqwest::Client;
use serde_json::{Value, json};

use crate::anthropic::{self, fetch::FetchOutcome};
use crate::cache::{Cache, DEFAULT_TTL};
use crate::config::Config;
use crate::deepseek;
use crate::error::{AppError, Result};
use crate::openai;
use crate::opencode;
use crate::openrouter;
use crate::theme::Theme;
use crate::usage::{
    AnthropicSnapshot, DeepseekSnapshot, OpenAiSnapshot, OpenAiSource, OpenRouterSnapshot,
    OpencodeSnapshot, UsageWindow, ZaiSnapshot,
};
use crate::vendor::{RenderOpts, VendorOutcome};
use crate::waybar::WaybarOutput;
use crate::widget::cli::{Cli, Vendor};
use crate::widget::pretty::print_pretty;
use crate::widget::render::{DEFAULT_FORMAT, RenderInput, render_anthropic};
use crate::zai;

/// Entry point — runs to completion and ALWAYS returns Ok with exit code 0
/// in the caller. Mirrors claudebar's `die()` invariant.
pub async fn run(cli: Cli) -> i32 {
    // Scroll-cycle short-circuit: don't render, just bump state + signal waybar.
    if cli.cycle_next || cli.cycle_prev {
        return run_cycle(&cli).await;
    }
    if let Some(secs) = cli.watch {
        return run_watch(cli, secs).await;
    }
    run_once(&cli, &mut std::io::stdout()).await;
    0
}

/// Cycle to the next/prev enabled vendor and signal waybar to refresh.
/// Always exits 0 — Waybar swallows non-zero exits anyway.
async fn run_cycle(cli: &Cli) -> i32 {
    let Ok(config) = Config::load() else {
        return 0;
    };
    let enabled = config.enabled_vendors();
    if enabled.is_empty() {
        return 0;
    }
    // Starting point: current persisted vendor, else config.primary, else
    // anthropic. resolved_vendor() encodes that precedence, minus the
    // `cli.vendor` override (cycle commands ignore --vendor on purpose).
    let start = match config.ui.primary {
        Some(id) if enabled.contains(&id) => id,
        _ => enabled[0],
    };
    let delta = if cli.cycle_next { 1 } else { -1 };
    let _ = crate::active::cycle(&enabled, start, delta);

    // Refresh the bar immediately. The Waybar module's `signal: 13` setting
    // means SIGRTMIN+13 re-runs the exec. SIGRTMIN is libc-dependent; the
    // shell-safe value on Linux glibc is signal 47 (= SIGRTMIN(34)+13).
    crate::waybar::request_refresh();
    0
}

async fn run_watch(cli: Cli, secs: u64) -> i32 {
    let interval = Duration::from_secs(secs.max(1));
    loop {
        // Clear screen + home cursor.
        print!("\x1b[2J\x1b[H");
        let _ = std::io::stdout().flush();
        run_once(&cli, &mut std::io::stdout()).await;
        println!();
        eprintln!("(re-rendering every {secs}s — press Ctrl-C to exit)");
        tokio::select! {
            _ = tokio::time::sleep(interval) => continue,
            _ = tokio::signal::ctrl_c() => return 0,
        }
    }
}

async fn run_once(cli: &Cli, out: &mut impl Write) {
    if cli.json {
        match build_json_output(cli).await {
            Ok(value) => {
                let _ = writeln!(out, "{}", serde_json::to_string(&value).unwrap_or_default());
            }
            Err(e) => {
                let _ = writeln!(out, "{}", json_failure(&e, cli));
            }
        }
        let _ = out.flush();
        return;
    }

    let output = match build_output(cli).await {
        Ok(o) => o,
        Err(e) => fallback(&e, cli),
    };

    if cli.output_json() {
        let _ = out.write_all(output.to_json_line().as_bytes());
    } else {
        let _ = print_pretty(out, &output);
    }
    let _ = out.flush();
}

async fn build_output(cli: &Cli) -> Result<WaybarOutput> {
    let config = Config::load()?;
    let vendor = cli.resolved_vendor(&config);
    if !config.is_enabled(vendor.to_id()) {
        return Err(AppError::Other(format!(
            "vendor {:?} is disabled in {}",
            vendor,
            crate::config::config_path_hint()
        )));
    }
    match vendor {
        Vendor::Anthropic => anthropic_output(cli, &config).await,
        Vendor::Openrouter => openrouter_output(cli, &config).await,
        Vendor::Openai => openai_output(cli, &config).await,
        Vendor::Zai => zai_output(cli, &config).await,
        Vendor::Deepseek => deepseek_output(cli, &config).await,
        Vendor::Opencode => opencode_output(cli, &config).await,
    }
}

async fn build_json_output(cli: &Cli) -> Result<Value> {
    let config = Config::load()?;
    let vendor = cli.resolved_vendor(&config);
    if !config.is_enabled(vendor.to_id()) {
        return Err(AppError::Other(format!(
            "vendor {:?} is disabled in {}",
            vendor,
            crate::config::config_path_hint()
        )));
    }
    match vendor {
        Vendor::Anthropic => anthropic_json(cli, &config).await,
        Vendor::Openrouter => openrouter_json(cli, &config).await,
        Vendor::Openai => openai_json(cli, &config).await,
        Vendor::Zai => zai_json(cli, &config).await,
        Vendor::Deepseek => deepseek_json(cli, &config).await,
        Vendor::Opencode => opencode_json(cli, &config).await,
    }
}

async fn anthropic_json(cli: &Cli, config: &Config) -> Result<Value> {
    let client = http_client()?;
    let cache = vendor_cache(cli, "anthropic")?;
    let creds_path = match cli.creds_path.as_deref() {
        Some(p) => p.to_path_buf(),
        None => match config.anthropic.credentials_path.as_deref() {
            Some(p) => p.to_path_buf(),
            None => anthropic::creds::default_path()?,
        },
    };
    let cache = cache
        .for_credentials(
            &creds_path,
            cfg!(target_os = "macos") && creds_path == anthropic::creds::default_path()?,
        )
        .map_err(|error| credential_file_error(error, &creds_path))?;
    let endpoints = anthropic::fetch::Endpoints::default();
    let outcome = anthropic::fetch::fetch_snapshot_with_policy(
        &client,
        &creds_path,
        &cache,
        &endpoints,
        DEFAULT_TTL,
        anthropic::fetch::FetchPolicy {
            allow_token_refresh: config.anthropic.allow_token_refresh,
            keychain: cli.keychain,
        },
    )
    .await
    .map_err(|error| credential_file_error(error, &creds_path))?;

    Ok(json_output(
        Vendor::Anthropic,
        outcome.stale,
        outcome.last_error,
        outcome.cache_age,
        anthropic_snapshot_json(&outcome.snapshot),
    ))
}

async fn openai_json(cli: &Cli, config: &Config) -> Result<Value> {
    let client = http_client()?;
    let cache = vendor_cache(cli, "openai")?;
    let creds_path = match config.openai.codex_auth_path.as_deref() {
        Some(p) => p.to_path_buf(),
        None => openai::creds::default_path()?,
    };
    let cache = cache
        .for_credentials(&creds_path, false)
        .map_err(|error| credential_file_error(error, &creds_path))?;
    let endpoints = openai::fetch::Endpoints::default();
    let outcome = openai::fetch::fetch_snapshot_with_policy(
        &client,
        &creds_path,
        &cache,
        &endpoints,
        DEFAULT_TTL,
        config.openai.allow_token_refresh,
    )
    .await
    .map_err(|error| credential_file_error(error, &creds_path))?;

    Ok(json_output(
        Vendor::Openai,
        outcome.stale,
        outcome.last_error,
        outcome.cache_age,
        openai_snapshot_json(&outcome.snapshot),
    ))
}

async fn zai_json(cli: &Cli, config: &Config) -> Result<Value> {
    let api_key = crate::config::resolve_api_key(
        "Zai",
        &config.zai.api_key_env,
        config.zai.api_key.as_deref(),
    )?;
    let client = http_client()?;
    let cache = vendor_cache(cli, "zai")?;
    let endpoints = zai::fetch::Endpoints::default();
    let outcome = zai::fetch_snapshot(
        &client,
        &api_key,
        &cache,
        &endpoints,
        DEFAULT_TTL,
        config.zai.plan_tier.as_deref(),
    )
    .await?;

    Ok(json_output(
        Vendor::Zai,
        outcome.stale,
        outcome.last_error,
        outcome.cache_age,
        zai_snapshot_json(&outcome.snapshot),
    ))
}

async fn openrouter_json(cli: &Cli, config: &Config) -> Result<Value> {
    let api_key = crate::config::resolve_api_key(
        "OpenRouter",
        &config.openrouter.api_key_env,
        config.openrouter.api_key.as_deref(),
    )?;
    let client = http_client()?;
    let cache = vendor_cache(cli, "openrouter")?;
    let endpoints = openrouter::fetch::Endpoints::default();
    let outcome =
        openrouter::fetch_snapshot(&client, &api_key, &cache, &endpoints, DEFAULT_TTL).await?;

    Ok(json_output(
        Vendor::Openrouter,
        outcome.stale,
        outcome.last_error,
        outcome.cache_age,
        openrouter_snapshot_json(&outcome.snapshot),
    ))
}

async fn deepseek_json(cli: &Cli, config: &Config) -> Result<Value> {
    let api_key = crate::config::resolve_api_key(
        "DeepSeek",
        &config.deepseek.api_key_env,
        config.deepseek.api_key.as_deref(),
    )?;
    let client = http_client()?;
    let cache = vendor_cache(cli, "deepseek")?;
    let endpoints = deepseek::fetch::Endpoints::default();
    let outcome =
        deepseek::fetch_snapshot(&client, &api_key, &cache, &endpoints, DEFAULT_TTL).await?;

    Ok(json_output(
        Vendor::Deepseek,
        outcome.stale,
        outcome.last_error,
        outcome.cache_age,
        deepseek_snapshot_json(&outcome.snapshot),
    ))
}

async fn opencode_json(cli: &Cli, config: &Config) -> Result<Value> {
    let api_key = opencode::creds::resolve(&config.opencode)?;
    let client = http_client()?;
    let cache = vendor_cache(cli, "opencode")?;
    let endpoints = opencode::fetch::Endpoints::default();
    let outcome =
        opencode::fetch_snapshot(&client, &api_key, &cache, &endpoints, DEFAULT_TTL).await?;

    Ok(json_output(
        Vendor::Opencode,
        outcome.stale,
        outcome.last_error,
        outcome.cache_age,
        opencode_snapshot_json(&outcome.snapshot),
    ))
}

async fn openai_output(cli: &Cli, config: &Config) -> Result<WaybarOutput> {
    let client = http_client()?;
    let cache = vendor_cache(cli, "openai")?;
    let creds_path = match config.openai.codex_auth_path.as_deref() {
        Some(p) => p.to_path_buf(),
        None => openai::creds::default_path()?,
    };
    let cache = cache.for_credentials(&creds_path, false)?;
    let endpoints = openai::fetch::Endpoints::default();
    let outcome = match openai::fetch::fetch_snapshot_with_policy(
        &client,
        &creds_path,
        &cache,
        &endpoints,
        DEFAULT_TTL,
        config.openai.allow_token_refresh,
    )
    .await
    {
        Ok(o) => o,
        Err(e) if e.is_transient() => return Ok(WaybarOutput::loading(cli.icon.as_deref())),
        Err(e) => return Err(e),
    };

    let theme = theme_from_cli(cli);
    let snap = outcome.snapshot.clone();
    let vendor_outcome: VendorOutcome = outcome.into();
    let opts = RenderOpts::from_cli(cli);
    Ok(openai::vendor::render(
        &vendor_outcome,
        &snap,
        &theme,
        &opts,
        Timestamp::now(),
    ))
}

async fn zai_output(cli: &Cli, config: &Config) -> Result<WaybarOutput> {
    let api_key = crate::config::resolve_api_key(
        "Zai",
        &config.zai.api_key_env,
        config.zai.api_key.as_deref(),
    )?;
    let client = http_client()?;
    let cache = vendor_cache(cli, "zai")?;
    let endpoints = zai::fetch::Endpoints::default();
    let outcome = match zai::fetch_snapshot(
        &client,
        &api_key,
        &cache,
        &endpoints,
        DEFAULT_TTL,
        config.zai.plan_tier.as_deref(),
    )
    .await
    {
        Ok(o) => o,
        Err(e) if e.is_transient() => return Ok(WaybarOutput::loading(cli.icon.as_deref())),
        Err(e) => return Err(e),
    };

    let theme = theme_from_cli(cli);
    let snap = outcome.snapshot.clone();
    let vendor_outcome: VendorOutcome = outcome.into();
    let opts = RenderOpts::from_cli(cli);
    Ok(zai::vendor::render(
        &vendor_outcome,
        &snap,
        &theme,
        &opts,
        Timestamp::now(),
    ))
}

async fn opencode_output(cli: &Cli, config: &Config) -> Result<WaybarOutput> {
    let api_key = opencode::creds::resolve(&config.opencode)?;
    let client = http_client()?;
    let cache = vendor_cache(cli, "opencode")?;
    let endpoints = opencode::fetch::Endpoints::default();
    let outcome =
        match opencode::fetch_snapshot(&client, &api_key, &cache, &endpoints, DEFAULT_TTL).await {
            Ok(o) => o,
            Err(e) if e.is_transient() => return Ok(WaybarOutput::loading(cli.icon.as_deref())),
            Err(e) => return Err(e),
        };

    let theme = theme_from_cli(cli);
    let snap = outcome.snapshot.clone();
    let vendor_outcome: VendorOutcome = outcome.into();
    let opts = RenderOpts::from_cli(cli);
    Ok(opencode::vendor::render(
        &vendor_outcome,
        &snap,
        &theme,
        &opts,
        Timestamp::now(),
    ))
}

async fn openrouter_output(cli: &Cli, config: &Config) -> Result<WaybarOutput> {
    let api_key = crate::config::resolve_api_key(
        "OpenRouter",
        &config.openrouter.api_key_env,
        config.openrouter.api_key.as_deref(),
    )?;
    let client = http_client()?;
    let cache = vendor_cache(cli, "openrouter")?;
    let endpoints = openrouter::fetch::Endpoints::default();
    let outcome = match openrouter::fetch_snapshot(
        &client,
        &api_key,
        &cache,
        &endpoints,
        DEFAULT_TTL,
    )
    .await
    {
        Ok(o) => o,
        Err(e) if e.is_transient() => return Ok(WaybarOutput::loading(cli.icon.as_deref())),
        Err(e) => return Err(e),
    };

    let theme = theme_from_cli(cli);

    let snap = outcome.snapshot.clone();
    let vendor_outcome: VendorOutcome = outcome.into();
    let opts = RenderOpts::from_cli(cli);
    Ok(openrouter::vendor::render(
        &vendor_outcome,
        &snap,
        &theme,
        &opts,
        Timestamp::now(),
    ))
}

async fn deepseek_output(cli: &Cli, config: &Config) -> Result<WaybarOutput> {
    let api_key = crate::config::resolve_api_key(
        "DeepSeek",
        &config.deepseek.api_key_env,
        config.deepseek.api_key.as_deref(),
    )?;
    let client = http_client()?;
    let cache = vendor_cache(cli, "deepseek")?;
    let endpoints = deepseek::fetch::Endpoints::default();
    let outcome =
        match deepseek::fetch_snapshot(&client, &api_key, &cache, &endpoints, DEFAULT_TTL).await {
            Ok(o) => o,
            Err(e) if e.is_transient() => return Ok(WaybarOutput::loading(cli.icon.as_deref())),
            Err(e) => return Err(e),
        };

    let theme = theme_from_cli(cli);
    let snap = outcome.snapshot.clone();
    let vendor_outcome: VendorOutcome = outcome.into();
    let opts = RenderOpts::from_cli(cli);
    Ok(deepseek::vendor::render(
        &vendor_outcome,
        &snap,
        &theme,
        &opts,
        Timestamp::now(),
    ))
}

async fn anthropic_output(cli: &Cli, config: &Config) -> Result<WaybarOutput> {
    let client = http_client()?;
    let cache = vendor_cache(cli, "anthropic")?;
    let creds_path = match cli.creds_path.as_deref() {
        Some(p) => p.to_path_buf(),
        None => match config.anthropic.credentials_path.as_deref() {
            Some(p) => p.to_path_buf(),
            None => anthropic::creds::default_path()?,
        },
    };
    let cache = cache.for_credentials(
        &creds_path,
        cfg!(target_os = "macos") && creds_path == anthropic::creds::default_path()?,
    )?;
    let endpoints = anthropic::fetch::Endpoints::default();
    let outcome = match anthropic::fetch::fetch_snapshot_with_policy(
        &client,
        &creds_path,
        &cache,
        &endpoints,
        DEFAULT_TTL,
        anthropic::fetch::FetchPolicy {
            allow_token_refresh: config.anthropic.allow_token_refresh,
            keychain: cli.keychain,
        },
    )
    .await
    {
        Ok(o) => o,
        Err(e) if e.is_transient() => {
            // Mirror claudebar's `loading_network` path.
            return Ok(WaybarOutput::loading(cli.icon.as_deref()));
        }
        Err(e) => return Err(e),
    };

    let theme = theme_from_cli(cli);

    Ok(render_with_theme(&outcome, &theme, cli))
}

fn render_with_theme(outcome: &FetchOutcome, theme: &Theme, cli: &Cli) -> WaybarOutput {
    let format_owned = cli
        .format
        .clone()
        .unwrap_or_else(|| DEFAULT_FORMAT.to_string());
    let input = RenderInput {
        outcome,
        theme,
        format: &format_owned,
        tooltip_format: cli.tooltip_format.as_deref(),
        icon: cli.icon.as_deref(),
        pace_tolerance: cli.pace_tolerance,
        format_pace_color: cli.format_pace_color,
        tooltip_pace_pts: cli.tooltip_pace_pts,
        now: Timestamp::now(),
    };
    render_anthropic(&input)
}

fn http_client() -> Result<Client> {
    crate::http::client().map_err(|e| AppError::Other(format!("http client init: {e}")))
}

fn vendor_cache(cli: &Cli, vendor: &str) -> Result<Cache> {
    match cli.cache_dir.as_deref() {
        Some(p) => Ok(Cache::at(p.join(vendor))),
        None => Cache::for_vendor(vendor),
    }
}

fn theme_from_cli(cli: &Cli) -> Theme {
    Theme::default().merged_with_omarchy().with_overrides(
        cli.color_low.clone(),
        cli.color_mid.clone(),
        cli.color_high.clone(),
        cli.color_critical.clone(),
    )
}

fn json_failure(error: &AppError, cli: &Cli) -> Value {
    let mut output = json!(fallback(error, cli));
    output["clear_snapshot"] = json!(true);
    if matches!(
        error,
        AppError::Credentials(_)
            | AppError::Http {
                status: 401 | 403,
                ..
            }
            | AppError::KeychainRequired
    ) {
        output["credentials_error"] = json!(true);
    }
    if matches!(error, AppError::KeychainRequired) {
        output["keychain_required"] = json!(true);
    }
    output
}

fn credential_file_error(error: AppError, creds_path: &Path) -> AppError {
    match error {
        AppError::Io { path, .. } if path == creds_path => {
            AppError::Credentials("Could not read the credentials file. Check your sign-in.".into())
        }
        other => other,
    }
}

fn json_output(
    vendor: Vendor,
    stale: bool,
    last_error: Option<(u16, String)>,
    cache_age: Option<Duration>,
    snapshot: Value,
) -> Value {
    json!({
        "vendor": vendor.to_id().slug(),
        "session_verified": true,
        "stale": stale,
        "cache_age_seconds": cache_age.map(|age| age.as_secs()),
        "last_error": last_error.map(|(status, body)| json!({
            "status": status,
            "body": body,
        })),
        "snapshot": snapshot,
    })
}

fn usage_window_json(window: &UsageWindow) -> Value {
    json!({
        "utilization_pct": window.utilization_pct,
        "resets_at": window.resets_at.map(crate::format::rfc3339),
        "window_seconds": window.window_duration.as_secs(),
    })
}

fn anthropic_snapshot_json(snapshot: &AnthropicSnapshot) -> Value {
    json!({
        "plan": snapshot.plan,
        "session": usage_window_json(&snapshot.session),
        "weekly": usage_window_json(&snapshot.weekly),
        "sonnet": snapshot.sonnet.as_ref().map(usage_window_json),
        "fable": snapshot.fable.as_ref().map(usage_window_json),
        "model_quotas": snapshot.model_quotas.iter().map(|quota| json!({
            "name": quota.name,
            "window": usage_window_json(&quota.window),
        })).collect::<Vec<_>>(),
        "weekly_breakdown": snapshot.weekly_breakdown.iter().map(|row| json!({
            "key": row.key,
            "name": row.name,
            "share_pct": row.share_pct,
            "limit_pct": row.limit_pct,
        })).collect::<Vec<_>>(),
        "extra": snapshot.extra.map(|extra| json!({
            "limit_cents": extra.limit.0,
            "spent_cents": extra.spent.0,
            "limit": extra.limit.fmt_dollars(),
            "spent": extra.spent.fmt_dollars(),
            "utilization_pct": extra.percent(),
        })),
    })
}

fn openai_snapshot_json(snapshot: &OpenAiSnapshot) -> Value {
    json!({
        "plan": snapshot.plan,
        "source": openai_source_json(snapshot.source),
        "session": snapshot.session.as_ref().map(usage_window_json),
        "weekly": snapshot.weekly.as_ref().map(usage_window_json),
        "code_review": snapshot.code_review.as_ref().map(usage_window_json),
        "credits": snapshot.credits.as_ref().map(|credits| json!({
            "balance": credits.balance,
            "has_credits": credits.has_credits,
            "unlimited": credits.unlimited,
            "approx_local_messages": credits.approx_local_messages.map(|(low, high)| json!({
                "low": low,
                "high": high,
            })),
            "approx_cloud_messages": credits.approx_cloud_messages.map(|(low, high)| json!({
                "low": low,
                "high": high,
            })),
        })),
    })
}

fn openai_source_json(source: OpenAiSource) -> &'static str {
    match source {
        OpenAiSource::CodexOauth => "codex_oauth",
        OpenAiSource::AdminKeyMtd => "admin_key_mtd",
        OpenAiSource::Unavailable => "unavailable",
    }
}

fn zai_snapshot_json(snapshot: &ZaiSnapshot) -> Value {
    json!({
        "plan": snapshot.plan,
        "session": snapshot.session.as_ref().map(usage_window_json),
        "weekly": snapshot.weekly.as_ref().map(usage_window_json),
        "mcp": snapshot.mcp.as_ref().map(usage_window_json),
    })
}

fn opencode_snapshot_json(snapshot: &OpencodeSnapshot) -> Value {
    json!({
        "plan": snapshot.plan,
        "session": snapshot.session.as_ref().map(usage_window_json),
        "weekly": snapshot.weekly.as_ref().map(usage_window_json),
        "monthly": snapshot.monthly.as_ref().map(usage_window_json),
    })
}

fn openrouter_snapshot_json(snapshot: &OpenRouterSnapshot) -> Value {
    json!({
        "label": snapshot.label,
        "total_credits": snapshot.total_credits,
        "total_usage": snapshot.total_usage,
        "usage_daily": snapshot.usage_daily,
        "usage_weekly": snapshot.usage_weekly,
        "usage_monthly": snapshot.usage_monthly,
        "is_free_tier": snapshot.is_free_tier,
        "limit": snapshot.limit,
        "limit_remaining": snapshot.limit_remaining,
        "balance": snapshot.balance(),
        "consumed_pct": snapshot.consumed_pct(),
    })
}

fn deepseek_snapshot_json(snapshot: &DeepseekSnapshot) -> Value {
    json!({
        "is_available": snapshot.is_available,
        "balance": snapshot.balance,
        "granted": snapshot.granted,
        "topped_up": snapshot.topped_up,
        "currency": snapshot.currency,
    })
}

/// Fallback output when everything goes wrong — always renders a `⚠` widget.
fn fallback(err: &AppError, _cli: &Cli) -> WaybarOutput {
    let tooltip = match err {
        AppError::Credentials(m) => format!("Credentials error.\n{m}"),
        AppError::SessionChanged => format!("Credentials error.\n{err}"),
        AppError::Http { status, body } => format!("HTTP {status}\n{body}"),
        AppError::Schema(m) => format!("API schema drift.\n{m}"),
        AppError::Io { path, source } => format!("I/O error at {}.\n{source}", path.display()),
        AppError::Other(m) | AppError::Transport(m) => m.clone(),
        AppError::Json(_) => "Invalid JSON data".into(),
        AppError::Toml => "Invalid TOML configuration".into(),
        AppError::RateLimited { .. } | AppError::KeychainRequired => err.to_string(),
        AppError::IoBare(e) => format!("I/O error: {e}"),
    };
    WaybarOutput::error(&tooltip)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::anthropic::fetch::FetchOutcome;
    use crate::usage::{AnthropicSnapshot, UsageWindow};

    fn cli_default() -> Cli {
        // clap's Default isn't derived for us; build from parse_from with no
        // args to get the canonical defaults.
        use clap::Parser;
        Cli::parse_from(["ai-usagebar"])
    }

    #[test]
    fn json_session_metadata_distinguishes_failures_from_cache_hits() {
        let ok = json_output(
            Vendor::Anthropic,
            true,
            None,
            Some(Duration::ZERO),
            json!({}),
        );
        assert_eq!(ok["session_verified"], true);
        assert!(ok.get("credentials_error").is_none());
        let error = json_failure(&AppError::Toml, &cli_default());
        assert_eq!(error["clear_snapshot"], true);
        assert!(error["text"].is_string());
        assert!(error.get("snapshot").is_none());
        assert!(error.get("keychain_required").is_none());
        assert!(error.get("credentials_error").is_none());
        let blocked = json_failure(&AppError::KeychainRequired, &cli_default());
        assert_eq!(blocked["keychain_required"], true);
        assert_eq!(blocked["clear_snapshot"], true);
        assert_eq!(blocked["credentials_error"], true);
        assert_eq!(blocked["text"], "⚠");
        assert!(blocked.get("snapshot").is_none());
    }

    #[test]
    fn json_distinguishes_credential_failures_from_other_errors() {
        let cli = cli_default();
        for error in [
            AppError::Credentials("missing token".into()),
            AppError::Http {
                status: 401,
                body: "Unauthorized".into(),
            },
            AppError::Http {
                status: 403,
                body: "Forbidden".into(),
            },
        ] {
            let output = json_failure(&error, &cli);
            assert_eq!(output["credentials_error"], true);
            assert_eq!(output["clear_snapshot"], true);
            assert!(output.get("snapshot").is_none());
        }
        for error in [
            AppError::SessionChanged,
            AppError::Schema("invalid usage response".into()),
            AppError::Http {
                status: 500,
                body: "Server error".into(),
            },
        ] {
            let output = json_failure(&error, &cli);
            assert!(output.get("credentials_error").is_none());
            assert_eq!(output["clear_snapshot"], true);
        }
    }

    #[test]
    fn only_io_at_the_credential_path_is_a_credential_failure() {
        let creds_path = Path::new("sample-credentials.json");
        let missing = std::io::Error::from(std::io::ErrorKind::NotFound);
        let credentials = credential_file_error(AppError::io_at(creds_path, missing), creds_path);
        assert!(matches!(credentials, AppError::Credentials(_)));

        let denied = std::io::Error::from(std::io::ErrorKind::PermissionDenied);
        let cache = credential_file_error(
            AppError::io_at("sample-cache/usage.json", denied),
            creds_path,
        );
        assert!(matches!(cache, AppError::Io { .. }));
    }

    #[tokio::test]
    async fn malformed_oauth_refresh_replies_do_not_signal_credential_failure() {
        let mut server = mockito::Server::new_async().await;
        let refresh = server
            .mock("POST", "/token")
            .with_body("{}")
            .expect(2)
            .create_async()
            .await;
        let usage = server.mock("GET", "/usage").expect(0).create_async().await;
        let client = Client::new();
        let dir = tempfile::TempDir::new().unwrap();
        let creds_path = dir.path().join("credentials.json");
        let cache = Cache::at(dir.path().join("cache"));
        cache.ensure_dir().unwrap();
        let token_url = format!("{}/token", server.url());
        let usage_url = format!("{}/usage", server.url());

        std::fs::write(
            &creds_path,
            r#"{"claudeAiOauth":{"accessToken":"AT","refreshToken":"RT","expiresAt":0}}"#,
        )
        .unwrap();
        let anthropic_error = anthropic::fetch::fetch_snapshot_with_policy(
            &client,
            &creds_path,
            &cache,
            &anthropic::fetch::Endpoints {
                token: token_url.clone(),
                usage: usage_url.clone(),
            },
            Duration::ZERO,
            anthropic::fetch::FetchPolicy {
                allow_token_refresh: true,
                ..Default::default()
            },
        )
        .await
        .unwrap_err();

        std::fs::write(
            &creds_path,
            r#"{"tokens":{"access_token":"AT","refresh_token":"RT","id_token":""}}"#,
        )
        .unwrap();
        let openai_error = openai::fetch::fetch_snapshot_with_policy(
            &client,
            &creds_path,
            &cache,
            &openai::fetch::Endpoints {
                token: token_url,
                usage: usage_url,
            },
            Duration::ZERO,
            true,
        )
        .await
        .unwrap_err();

        let cli = cli_default();
        for error in [anthropic_error, openai_error] {
            assert!(matches!(error, AppError::Schema(_)));
            assert!(
                json_failure(&error, &cli)
                    .get("credentials_error")
                    .is_none()
            );
        }
        refresh.assert_async().await;
        usage.assert_async().await;
    }

    fn dummy_outcome() -> FetchOutcome {
        FetchOutcome {
            snapshot: AnthropicSnapshot {
                plan: "Test".into(),
                session: UsageWindow {
                    utilization_pct: 25,
                    resets_at: None,
                    window_duration: jiff::SignedDuration::from_hours(5),
                },
                weekly: UsageWindow {
                    utilization_pct: 10,
                    resets_at: None,
                    window_duration: jiff::SignedDuration::from_hours(24 * 7),
                },
                sonnet: None,
                fable: None,
                model_quotas: Vec::new(),
                weekly_breakdown: Vec::new(),
                extra: None,
            },
            stale: false,
            last_error: None,
            cache_age: None,
        }
    }

    #[test]
    fn render_with_theme_uses_cli_overrides() {
        let cli = {
            let mut c = cli_default();
            c.format = Some("test:{session_pct}".into());
            c.color_low = Some("#123456".into());
            c
        };
        let outcome = dummy_outcome();
        let theme = Theme::default().with_overrides(cli.color_low.clone(), None, None, None);
        let out = render_with_theme(&outcome, &theme, &cli);
        // Bar text should contain our format substitution, wrapped in the
        // overridden low-color span.
        assert!(out.text.contains("test:25"));
        assert!(out.text.contains("#123456"));
    }

    #[test]
    fn fallback_wraps_credentials_error_in_warning() {
        let err = AppError::Credentials("missing token".into());
        let out = fallback(&err, &cli_default());
        assert_eq!(out.text, "⚠");
        assert!(out.tooltip.contains("missing token"));
    }
}
