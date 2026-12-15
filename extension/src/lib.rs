//! The ghf client. Installed twice: as `ghf`, and as `git-hf` so Git runs
//! it as `git hf`.

mod capture;
mod cli;
mod cmd;
mod config;
mod error;
mod git;
mod hooks;
mod listing;
mod materialize;
#[doc(hidden)]
pub mod platform;
mod refs;
mod remote;
mod scan;
mod store;
mod tail;
#[cfg(test)]
mod testutil;
mod timing;
mod tls;
mod watch;
mod workspace;

use std::process;

use clap::error::ErrorKind;
use clap::{CommandFactory, FromArgMatches};
use ghf_proto::{ErrorCode, ExitCode, Response};
use serde_json::json;

use cli::{Cli, Command, HooksCommand, SkillCommand, TraceCommand};
use cmd::{Env, Out};
use error::{Failure, Result};

/// How the user invoked us: `ghf`, or `git hf` (Git runs `git-hf`).
fn display_name() -> &'static str {
    let argv0 = std::env::args_os().next().unwrap_or_default();
    match std::path::Path::new(&argv0)
        .file_stem()
        .and_then(|s| s.to_str())
    {
        Some("ghf") => "ghf",
        _ => "git hf",
    }
}

/// Entry point for both binaries.
pub fn run() {
    let display = display_name();
    let parsed = Cli::command()
        .name(display)
        .bin_name(display)
        .try_get_matches()
        .and_then(|m| Cli::from_arg_matches(&m));
    let cli = match parsed {
        Ok(cli) => cli,
        Err(err) => {
            let wants_json = std::env::args().any(|a| a == "--json");
            let is_info = matches!(
                err.kind(),
                ErrorKind::DisplayHelp | ErrorKind::DisplayVersion
            );
            if wants_json && !is_info {
                let msg = err.render().to_string();
                emit_json(&Response::err("", ErrorCode::Usage, msg.trim(), None));
                process::exit(ExitCode::Usage as i32);
            }
            err.exit();
        }
    };

    // Hooks answer in the harness's format, not the ghf envelope.
    if let Command::Hook { harness } = cli.command {
        process::exit(hooks::run(harness));
    }

    // The watcher runs until interrupted and reports one line per checkpoint.
    if let Command::Watch { debounce, max_wait } = &cli.command {
        let result = watch_main(cli.json, display, debounce, max_wait);
        if let Err(f) = result {
            if cli.json {
                emit_json(&Response::err("watch", f.code, &f.message, f.data));
            } else {
                eprintln!("{display} watch: {} ({})", f.message, f.code);
            }
            process::exit(f.code.exit_code() as i32);
        }
        return;
    }

    // Tail streams one line per event, like the watcher.
    if let Command::Tail { .. } = &cli.command {
        if let Err(f) = tail_main(&cli.command, cli.json) {
            if cli.json {
                emit_json(&Response::err("tail", f.code, &f.message, f.data));
            } else {
                eprintln!("{display} tail: {} ({})", f.message, f.code);
            }
            process::exit(f.code.exit_code() as i32);
        }
        return;
    }

    let name = cli.command.name();
    let env = Env {
        cwd: std::env::current_dir().unwrap_or_else(|_| ".".into()),
        json: cli.json,
    };
    let result = match (&cli.idempotency_key, cli.command.mutating()) {
        (Some(key), true) => idempotent(&env, key, &cli.command),
        _ => dispatch(&env, &cli.command).map(|o| (o, false)),
    };
    match result {
        Ok((out, _replayed)) => {
            if cli.json {
                emit_json(&Response::ok(name, out.data));
            } else if !out.human.is_empty() {
                println!("{}", out.human);
            }
        }
        Err(f) => {
            if cli.json {
                emit_json(&Response::err(name, f.code, &f.message, f.data));
            } else {
                eprintln!("{display} {name}: {} ({})", f.message, f.code);
            }
            process::exit(f.code.exit_code() as i32);
        }
    }
}

fn watch_main(json: bool, display: &str, debounce: &str, max_wait: &str) -> Result<()> {
    let ms = |s: &str| {
        ghf_proto::retention::parse_duration_ms(s)
            .filter(|ms| *ms > 0)
            .map(|ms| std::time::Duration::from_millis(ms as u64))
            .ok_or_else(|| {
                Failure::new(
                    ErrorCode::Usage,
                    format!("invalid duration {s:?}; use e.g. 2s or 500ms"),
                )
            })
    };
    let opts = watch::Options {
        debounce: ms(debounce)?,
        max_wait: ms(max_wait)?,
        json,
    };
    let cwd = std::env::current_dir().unwrap_or_else(|_| ".".into());
    let ws = workspace::Workspace::open(&cwd)?;
    watch::run(&ws, &opts, display)
}

fn tail_main(command: &Command, json: bool) -> Result<()> {
    let Command::Tail {
        follow,
        lines,
        trace,
        author,
        annotations,
        stat,
    } = command
    else {
        unreachable!("only called for tail")
    };
    let opts = tail::Options {
        follow: *follow,
        lines: *lines,
        trace: trace.clone(),
        author: author.clone(),
        annotations: capture::parse_annotations(annotations)?,
        stat: *stat,
        json,
    };
    let cwd = std::env::current_dir().unwrap_or_else(|_| ".".into());
    // Same refusal as every other command in a repository without `.ghf`.
    let ws = workspace::Workspace::open(&cwd)?;
    tail::run(&ws.store, &opts)
}

/// The arguments that identify a command for its idempotency key: all of
/// them except `--json` and the key option itself.
fn fingerprint_args(args: impl IntoIterator<Item = String>) -> Vec<String> {
    let mut out = Vec::new();
    let mut args = args.into_iter();
    while let Some(a) = args.next() {
        if a == "--idempotency-key" {
            args.next();
        } else if a != "--json" && !a.starts_with("--idempotency-key=") {
            out.push(a);
        }
    }
    out
}

/// Run a mutating command at most once per key. The key is reserved before
/// the command runs; a replay returns the stored result, success or
/// failure; reusing a key with different arguments, or while its first run
/// is still going, is an error.
fn idempotent(env: &Env, key: &str, command: &Command) -> Result<(Out, bool)> {
    let repo = git::Repo::discover(&env.cwd)?;
    let store = store::Store::open(&repo.common_dir)?;
    let args = fingerprint_args(std::env::args().skip(1));
    let fingerprint = format!("{} {}", repo.root.display(), args.join("\u{1f}"));
    let stale_ms = std::env::var("GHF_IDEMPOTENCY_STALE")
        .ok()
        .and_then(|s| ghf_proto::retention::parse_duration_ms(&s))
        .unwrap_or(10 * 60 * 1000);
    match store.claim_idempotent(key, &fingerprint, stale_ms)? {
        store::Claim::Run => {}
        store::Claim::Conflict => fail_idem(key)?,
        store::Claim::Busy {
            started_at,
            stale_at,
        } => {
            return Err(Failure::new(
                ErrorCode::IdempotencyInProgress,
                format!(
                    "a run with idempotency key {key:?} has not finished yet; retry when it ends"
                ),
            )
            .with_data(json!({"key": key, "started_at": started_at, "stale_at": stale_at})));
        }
        store::Claim::Succeeded(data) => {
            let data: serde_json::Value = serde_json::from_str(&data)?;
            return Ok((
                Out {
                    human: format!("already done (idempotency key {key})"),
                    data: json!({"replayed": true, "result": data}),
                },
                true,
            ));
        }
        store::Claim::Failed(stored) => {
            let e: serde_json::Value = serde_json::from_str(&stored)?;
            let code = e["code"]
                .as_str()
                .and_then(ErrorCode::parse)
                .unwrap_or(ErrorCode::Internal);
            return Err(
                Failure::new(code, e["message"].as_str().unwrap_or_default().to_owned())
                    .with_data(json!({"replayed": true, "result": e["data"]})),
            );
        }
    }
    match dispatch(env, command) {
        Ok(out) => {
            store.finish_idempotent(
                key,
                store::IdemState::Succeeded,
                &serde_json::to_string(&out.data)?,
            )?;
            Ok((out, false))
        }
        Err(f) => {
            let stored = json!({"code": f.code, "message": f.message, "data": f.data});
            store.finish_idempotent(key, store::IdemState::Failed, &stored.to_string())?;
            Err(f)
        }
    }
}

fn fail_idem(key: &str) -> Result<()> {
    Err(Failure::new(
        ErrorCode::IdempotencyConflict,
        format!("idempotency key {key:?} was already used with different arguments"),
    ))
}

fn dispatch(env: &Env, command: &Command) -> Result<Out> {
    match command {
        Command::Init {
            server,
            repository,
            strict,
            trust,
            ca_cert,
            force,
        } => cmd::init(
            env,
            cmd::InitArgs {
                server: server.clone(),
                repository: repository.clone(),
                strict: *strict,
                trust: *trust,
                ca_cert: ca_cert.clone(),
                force: *force,
            },
        ),
        Command::Status => cmd::status(env),
        Command::Checkpoint {
            message,
            annotations,
            takeover,
            trace_name,
            force,
        } => cmd::checkpoint(
            env,
            cmd::CheckpointArgs {
                message: message.clone(),
                annotations: annotations.clone(),
                takeover: *takeover,
                trace_name: trace_name.clone(),
                force: *force,
            },
        ),
        Command::Sync { background } => cmd::sync(env, *background),
        Command::Trust { url, ca_cert } => cmd::trust(env, url.clone(), ca_cert.as_deref()),
        Command::Login { server } => cmd::login(env, server.clone()),
        Command::Prune { dry_run } => cmd::prune(env, *dry_run),
        Command::Hook { .. } | Command::Watch { .. } | Command::Tail { .. } => {
            unreachable!("handled in main")
        }
        Command::Skill(SkillCommand::Show) => Ok(Out {
            human: hooks::SKILL.trim_end().to_owned(),
            data: json!({"skill": hooks::SKILL}),
        }),
        Command::Skill(SkillCommand::Install { scope }) => {
            let root = git::Repo::discover(&env.cwd).map(|r| r.root);
            let (path, changed) = hooks::install_skill(*scope, root.ok().as_deref())?;
            Ok(Out {
                human: format!(
                    "{} {}",
                    if changed { "wrote" } else { "up to date:" },
                    path.display()
                ),
                data: json!({"path": path, "changed": changed}),
            })
        }
        Command::Hooks(h) => {
            let (harness, scope, action) = match h {
                HooksCommand::Install { harness, scope } => (*harness, *scope, "install"),
                HooksCommand::Uninstall { harness, scope } => (*harness, *scope, "uninstall"),
                HooksCommand::Status { harness, scope } => (*harness, *scope, "status"),
            };
            let root = git::Repo::discover(&env.cwd)?.root;
            let (path, changed, installed) = hooks::manage(harness, scope, &root, action)?;
            Ok(Out {
                human: format!(
                    "{}: ghf hooks {} ({})",
                    path.display(),
                    if installed {
                        "installed"
                    } else {
                        "not installed"
                    },
                    if changed { "updated" } else { "unchanged" }
                ),
                data: json!({"path": path, "changed": changed, "installed": installed}),
            })
        }
        Command::Trace(t) => match t {
            TraceCommand::List { state, all } => cmd::trace_list(env, state.clone(), *all),
            TraceCommand::Log {
                trace,
                annotations,
                limit,
            } => cmd::trace_log(env, trace.clone(), annotations.clone(), *limit),
            TraceCommand::Diff { a, b, patch } => {
                cmd::trace_diff(env, a.clone(), b.clone(), *patch)
            }
            TraceCommand::Restore { checkpoint, target } => cmd::trace_restore(
                env,
                checkpoint.clone(),
                target.worktree.clone(),
                target.in_place,
                target.force,
                target.index,
            ),
            TraceCommand::Apply {
                range,
                write_conflicts,
            } => cmd::trace_apply(env, range.clone(), *write_conflicts),
            TraceCommand::Fork {
                checkpoint,
                worktree,
                index,
            } => cmd::trace_fork(env, checkpoint.clone(), worktree.clone(), *index),
            TraceCommand::Close { trace } => cmd::trace_close(env, trace.clone()),
            TraceCommand::Finalize {
                trace,
                commit,
                abandoned,
            } => cmd::trace_finalize(env, trace.clone(), commit.clone(), *abandoned),
            TraceCommand::Pin { trace } => {
                cmd::trace_hold(env, trace.clone(), "pin".into(), None, false)
            }
            TraceCommand::Unpin { trace } => {
                cmd::trace_hold(env, trace.clone(), "pin".into(), None, true)
            }
            TraceCommand::Hold {
                trace,
                name,
                expires,
            } => cmd::trace_hold(env, trace.clone(), name.clone(), expires.clone(), false),
            TraceCommand::Release { trace, name } => {
                cmd::trace_hold(env, trace.clone(), name.clone(), None, true)
            }
        },
    }
}

fn emit_json(resp: &Response) {
    println!(
        "{}",
        serde_json::to_string(resp).expect("response serializes")
    );
}

#[cfg(test)]
mod tests {
    use super::fingerprint_args;

    #[test]
    fn fingerprint_drops_only_the_key_option() {
        let args = |v: &[&str]| fingerprint_args(v.iter().map(|s| s.to_string()));
        assert_eq!(
            args(&["trace", "close", "k", "--idempotency-key", "k", "--json"]),
            ["trace", "close", "k"]
        );
        assert_eq!(
            args(&["--idempotency-key=k", "checkpoint", "-m", "k"]),
            ["checkpoint", "-m", "k"]
        );
    }
}
