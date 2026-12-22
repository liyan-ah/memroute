mod cli;
mod commands;
mod config;
mod dependency;
mod events;
mod manifest;
mod search;
mod section;
mod source;
mod template;
mod util;
mod vocab;

use std::sync::atomic::Ordering;

use anyhow::Result;
use clap::Parser;

use cli::{Cli, Command};

fn main() -> Result<()> {
    let cli = Cli::parse();
    util::JSON_OUTPUT.store(cli.json, Ordering::Relaxed);
    util::NO_INDEX.store(cli.no_index, Ordering::Relaxed);
    let root = config::canonical_or_original(cli.root.clone().unwrap_or(std::env::current_dir()?))?;
    let config = config::load_config(&root)?;
    let event_log = events::event_log_for_cli(&root, &cli);

    match cli.command {
        Command::Index(args) => {
            commands::index::index_command(&root, &config, args, event_log.as_ref())
        }
        Command::Route(args) => {
            commands::route::route_command(&root, &config, args, event_log.as_ref())
        }
        Command::List(args) => {
            commands::list::list_command(&root, &config, &args, event_log.as_ref())
        }
        Command::Audit(args) => {
            commands::audit::audit_command(&root, &config, &args, event_log.as_ref())
        }
        Command::Review(args) => {
            commands::review::review_command(&root, &config, args, event_log.as_ref())
        }
        Command::Impact(args) => {
            commands::impact::impact_command(&root, &config, args, event_log.as_ref())
        }
        Command::Feedback(args) => commands::feedback::feedback_command(args, event_log.as_ref()),
        Command::Analyze(args) => {
            commands::analyze::analyze_command(&config, &args, event_log.as_ref())
        }
        Command::Vocab(args) => commands::vocab::vocab_command(&root, &config, args),
        Command::Plan(args) => commands::plan::plan_command(&root, &config, args),
        Command::Create(args) => {
            commands::write::create_command(&root, &config, args, event_log.as_ref())
        }
        Command::Update(args) => {
            commands::write::update_command(&root, &config, args, event_log.as_ref())
        }
        Command::Delete(args) => {
            commands::write::delete_command(&root, &config, args, event_log.as_ref())
        }
        Command::Batch(args) => {
            commands::batch::batch_command(&root, &config, args, event_log.as_ref())
        }
    }
}
