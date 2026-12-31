// The MCP `write` tool schema carries every write parameter in one JSON
// object; serde_json's `json!` macro needs a deeper expansion budget than the
// default 128 for that literal.
#![recursion_limit = "256"]

mod cli;
mod commands;
mod config;
mod dependency;
mod duplicates;
mod error;
mod events;
mod knowledge_health;
mod links;
mod manifest;
mod recall;
mod search;
mod secret_scan;
mod section;
mod source;
mod template;
mod util;
mod vocab;

use std::sync::atomic::Ordering;

use anyhow::Result;
use clap::Parser;

use cli::{Cli, Command};

fn main() {
    let cli = Cli::parse();
    util::JSON_OUTPUT.store(cli.json, Ordering::Relaxed);
    util::NO_INDEX.store(cli.no_index, Ordering::Relaxed);
    if let Err(error) = run(cli) {
        error::report(&error);
        std::process::exit(1);
    }
}

fn run(cli: Cli) -> Result<()> {
    // `init` and `mcp` resolve (or create) their own workspace root and must
    // bypass the ordinary discovery below, which fails when no workspace
    // exists yet: `init` creates it, `mcp` falls back to the per-user default.
    match &cli.command {
        Command::Init(args) => {
            let root = match &cli.root {
                Some(root) => root.clone(),
                None => std::env::current_dir()?,
            };
            let event_log = events::event_log_for_cli(&root, &cli);
            return commands::workspace::init_command(&root, args, event_log.as_ref());
        }
        Command::Mcp(args) => {
            return commands::mcp::mcp_command(args.clone(), cli.root.as_ref());
        }
        _ => {}
    }

    let root = if let Some(root) = cli.root.clone() {
        config::canonical_or_original(root)?
    } else {
        let start = std::env::current_dir()?;
        config::discover_root(&start).ok_or_else(|| {
            anyhow::anyhow!(
                "no memroute.toml found in {} or any ancestor directory; \
                 pass --root <workspace-root>",
                start.display()
            )
        })?
    };
    let config = config::load_config(&root)?;
    let event_log = events::event_log_for_cli(&root, &cli);

    match cli.command {
        Command::Index(args) => {
            commands::index::index_command(&root, &config, args, event_log.as_ref())
        }
        Command::Route(args) => {
            commands::route::route_command(&root, &config, &args, event_log.as_ref())
        }
        Command::List(args) => {
            commands::list::list_command(&root, &config, &args, event_log.as_ref())
        }
        Command::Audit(args) => {
            commands::audit::audit_command(&root, &config, &args, event_log.as_ref())
        }
        Command::Review(args) => {
            commands::review::review_command(&root, &config, &args, event_log.as_ref())
        }
        Command::Impact(args) => {
            commands::impact::impact_command(&root, &config, args, event_log.as_ref())
        }
        Command::Status(args) => {
            commands::status::status_command(&root, &config, &args, event_log.as_ref())
        }
        Command::TaskContext(args) => {
            commands::agent::task_context_command(&root, &config, &args, event_log.as_ref())
        }
        Command::FinishTask(args) => {
            commands::agent::finish_task_command(&root, &config, &args, event_log.as_ref())
        }
        Command::Prompt(args) => {
            commands::agent::prompt_command(&root, &config, &args, event_log.as_ref())
        }
        Command::Init(_) | Command::Mcp(_) => {
            unreachable!("init/mcp are dispatched before workspace discovery")
        }
        Command::Session(args) => {
            commands::session::session_command(&root, &config, args, event_log.as_ref())
        }
        Command::Gaps(args) => {
            commands::gaps::gaps_command(&root, &config, &args, event_log.as_ref())
        }
        Command::Feedback(args) => {
            commands::feedback::feedback_command(&root, args, event_log.as_ref())
        }
        Command::Analyze(args) => {
            commands::analyze::analyze_command(&config, &args, event_log.as_ref())
        }
        Command::Eval(args) => commands::eval::eval_command(&root, &config, &args),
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
