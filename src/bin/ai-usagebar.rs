//! Widget entry point and synchronous Claude Code status line capture.

use ai_usagebar::widget::cli::Cli;
use ai_usagebar::widget::run::run;
use clap::Parser;

#[path = "ai-usagebar/statusline.rs"]
mod statusline;

fn main() {
    if let Some(mode) = statusline::Mode::from_args(std::env::args_os().skip(1)) {
        statusline::run(mode);
        return;
    }

    let cli = Cli::parse();
    let rt = match tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
    {
        Ok(rt) => rt,
        Err(_) => {
            // Catastrophic — emit the always-valid ⚠ JSON and exit 0.
            println!(
                r#"{{"text":"⚠","tooltip":"failed to create tokio runtime","class":"critical"}}"#
            );
            std::process::exit(0);
        }
    };
    let code = rt.block_on(run(cli));
    std::process::exit(code);
}
