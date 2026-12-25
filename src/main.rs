mod anilist;
mod anilist_live;
mod anilist_sync;
mod app;
mod config;
mod handlers;
mod mal;
mod mangadex;
mod novel;
mod player;
mod screens;
mod trailer;
mod utils;

use crate::app::App;
use crate::utils::terminalCapabilities::set_input_flags;
use anyhow::Result;
use config::Config;

fn parse_cli() -> bool {
    for arg in std::env::args().skip(1) {
        match arg.as_str() {
            "-v" | "--version" => {
                println!("{}", env!("CARGO_PKG_VERSION"));
                return true;
            }
            "-e" | "--edit" => {
                Config::open_in_editor();
                return true;
            }
            "-c" | "--config-path" => {
                return true;
            }
            "--anilist-login" => {
                if let Err(e) = anilist_sync::login() {
                    eprintln!("{e}");
                }
                return true;
            }
            "--anilist-logout" => {
                if let Err(e) = anilist_sync::logout() {
                    eprintln!("{e}");
                }
                return true;
            }
            "-d" | "--dub" => {
                player::DUB.store(true, std::sync::atomic::Ordering::Relaxed);
            }
            "-h" | "--help" => {
                println!("Usage: mal-tui [OPTIONS]");
                println!();
                println!("Options:");
                println!("  -h, --help       Show this help message");
                println!("  -v, --version    Show version information");
                println!("  -e, --edit       Edit the configuration file");
                println!("  -d, --dub        Play the dubbed version");
                println!("  --anilist-login  Copy list changes to your AniList account");
                println!("  --anilist-logout Stop copying list changes to AniList");
                return true;
            }
            _ => {}
        }
    }

    false
}

#[tokio::main]
async fn main() -> Result<()> {


    let run_command = parse_cli();
    if run_command {
        return Ok(());
    }

    // grab picker before anything else
    let _ = utils::terminalCapabilities::get_picker();
    Config::migrate_from_mal_cli();

    let terminal = ratatui::init();
    let _ = Config::init();
    let _ = std::fs::create_dir_all(Config::data_dir()).is_ok();

    // enable mouse capture, and enhanced keyboard input
    set_input_flags()?;

    // start the app
    let mut app = App::new(terminal);
    app.run()?;
    anilist_sync::finish(std::time::Duration::from_secs(5));

    Ok(())
}
