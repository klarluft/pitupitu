//! `pitupitu`, the box agent: it links this machine's agents, running in
//! herdr, to pitupitu cloud, where the conversation happens. `setup` signs
//! the box in, makes the home folder, offers to install herdr when it is
//! missing, installs the user service and asks the person to open herdr;
//! `connect` is what the service runs, connecting to the herdr the person
//! keeps open; `update`
//! updates the box agent or herdr when the person asks; `prefs`, `box`,
//! `default` and `settings` change the account's settings; `follow`,
//! `unfollow` and `sessions` choose which sessions pitupitu follows; `todo`,
//! `idea`, `remind`, `schedule` and `when` keep the person's list, reminders
//! and schedules; `--skill` teaches the person's agents all of this.

use anyhow::{bail, Result};
use clap::{CommandFactory, Parser, Subcommand};
use herdr::HerdrCli;
use pitupitu::config::Config;
use pitupitu::{
    config, device, herdr_box, home, inventory, jobs, link, list, mac_folders, service, sessions,
    settings, skill, update,
};
use serde_json::{json, Value};
use std::io::{BufRead, IsTerminal, Write};
use std::path::PathBuf;
use std::sync::{Arc, Mutex};

#[derive(Parser)]
#[command(
    name = "pitupitu",
    version,
    about = "Links this machine's coding agents, running in herdr, to pitupitu cloud"
)]
struct Cli {
    /// Config file (default: $PITUPITU_CONFIG or ~/.config/pitupitu/pitupitu.toml).
    #[arg(long, global = true)]
    config: Option<PathBuf>,
    /// Print JSON instead of text.
    #[arg(long, global = true)]
    json: bool,
    /// Print the skill that teaches an agent to install and configure pitupitu.
    #[arg(long)]
    skill: bool,
    #[command(subcommand)]
    cmd: Option<Cmd>,
}

#[derive(Subcommand)]
enum Cmd {
    /// Sign this machine in, make pitupitu's folder, offer to install herdr
    /// if it is missing, and have pitupitu start by itself (a user service).
    Setup {
        /// pitupitu's own folder (default: ~/pitupitu, or the one set before).
        #[arg(long)]
        home: Option<String>,
        /// Sign in again even if this machine is already signed in.
        #[arg(long)]
        relink: bool,
        /// What this machine is called in pitupitu (default: its hostname).
        #[arg(long = "box")]
        box_name: Option<String>,
        /// Do not make pitupitu start by itself (no user service).
        #[arg(long)]
        no_service: bool,
        /// Only print the sign-in link; do not try to open a browser.
        #[arg(long)]
        no_browser: bool,
        /// Do not draw the sign-in link as a QR code.
        #[arg(long)]
        no_qr: bool,
        /// Linux: keep pitupitu running while you are logged out, without
        /// asking (`loginctl enable-linger`).
        #[arg(long, conflicts_with = "no_linger")]
        linger: bool,
        /// Linux: do not ask about running while you are logged out.
        #[arg(long)]
        no_linger: bool,
    },
    /// Hold the link to pitupitu cloud open (what the service runs).
    Connect,
    /// The account, the home folder, herdr and the service, as this box sees them.
    Status,
    /// Stop and remove the user service. The config, home folder and herdr stay.
    Uninstall,
    /// Update this box agent (the default), herdr, or both: shows the
    /// newer version and what is running, asks, then installs it the way
    /// it was installed. Running sessions are not touched.
    Update {
        /// box (this box agent), herdr, or all.
        #[arg(default_value = "box", value_parser = clap::builder::PossibleValuesParser::new(["box", "herdr", "all"]))]
        what: String,
        /// Update without asking (needed when there is no terminal).
        #[arg(long)]
        yes: bool,
        /// Only say whether a newer version exists.
        #[arg(long)]
        check: bool,
        /// Replace the binary but leave the service running the old one.
        #[arg(long)]
        no_restart: bool,
    },
    /// What pitupitu knows about you and your machines (read in every conversation).
    Prefs {
        #[command(subcommand)]
        action: Option<PrefsCmd>,
    },
    /// This box's name, note, agent, on/off and history.
    #[command(name = "box")]
    Box {
        #[command(subcommand)]
        action: BoxCmd,
    },
    /// What pitupitu brings up between turns unasked: mine (the sessions
    /// you follow), all (every session) or quiet (nothing unless asked).
    Updates {
        #[arg(value_parser = clap::builder::PossibleValuesParser::new(settings::UPDATES))]
        mode: String,
    },
    /// The agent a session gets when you don't say: claude, codex, kiro,
    /// opencode, … or auto (the one the machine has; with several,
    /// pitupitu asks).
    Agent {
        #[arg(value_parser = clap::builder::PossibleValuesParser::new(settings::AGENTS))]
        name: String,
    },
    /// The model an agent runs on when you don't say (`pitupitu model claude opus`).
    Model {
        /// The agent: claude, codex, kiro, opencode, ….
        #[arg(value_parser = clap::builder::PossibleValuesParser::new(settings::AGENT_KINDS))]
        agent: String,
        /// The model as the CLI names it (opus, sonnet, gpt-5, …).
        #[arg(required_unless_present = "clear")]
        model: Option<String>,
        /// Back to the agent's own default model.
        #[arg(long)]
        clear: bool,
    },
    /// Folders on this box with a name you say ("in acme, run the tests").
    Place {
        #[command(subcommand)]
        action: PlaceCmd,
    },
    /// Every named folder, on every box.
    Places,
    /// The box used when a request does not say which.
    Default {
        /// A box name, as `pitupitu settings` lists them.
        #[arg(required_unless_present = "clear")]
        name: Option<String>,
        /// No default: pitupitu asks.
        #[arg(long)]
        clear: bool,
    },
    /// All of the account's settings and boxes.
    Settings,
    /// Follow a session: pitupitu tells you when it finishes or needs you.
    /// With no name, the session this runs in.
    Follow {
        /// The session's pane id (as `pitupitu sessions` lists it) or
        /// words from its title.
        session: Vec<String>,
        /// Stop following it (the same as `pitupitu unfollow`).
        #[arg(long)]
        off: bool,
    },
    /// Stop following a session. With no name, the session this runs in.
    Unfollow {
        /// The session's pane id or words from its title.
        session: Vec<String>,
    },
    /// This box's sessions, and which ones pitupitu follows (●).
    Sessions {
        /// Another of your boxes, as `pitupitu settings` lists them.
        #[arg(long = "box", value_name = "NAME")]
        on: Option<String>,
    },
    /// Bring a session to the front in herdr on its machine. With no name,
    /// the session this runs in.
    Show {
        /// The session's pane id (as `pitupitu sessions` lists it) or
        /// words from its title.
        session: Vec<String>,
        /// A session on another of your boxes, as `pitupitu settings`
        /// lists them.
        #[arg(long = "box", value_name = "NAME")]
        on: Option<String>,
    },
    /// The pitupitu skill for Claude Code and Codex.
    Skill {
        #[command(subcommand)]
        action: SkillCmd,
    },
    /// The list: things to do and ideas. With nothing after it, the open ones.
    #[command(args_conflicts_with_subcommands = true)]
    Todo {
        #[command(subcommand)]
        action: Option<TodoCmd>,
        #[command(flatten)]
        list: TodoList,
    },
    /// Put an idea on the list (the same as `pitupitu todo add --idea`).
    Idea {
        #[arg(required = true)]
        text: Vec<String>,
        /// It is about the project of the current folder.
        #[arg(long, conflicts_with = "project")]
        here: bool,
        /// It is about this project (its name or key).
        #[arg(long)]
        project: Option<String>,
    },
    /// A reminder (`pitupitu remind "tomorrow 9am" call the bank`): the
    /// first argument is the whole time, quoted when it has spaces.
    Remind {
        /// When: "in 20 minutes", 20m, "tomorrow 9am", "every monday 8:30", …
        when: String,
        /// What to remind you of.
        #[arg(required = true)]
        text: Vec<String>,
        /// The list item it is about (its id).
        #[arg(long)]
        todo: Option<String>,
    },
    /// Reminders and scheduled sessions. With nothing after it, all of them.
    Schedule {
        #[command(subcommand)]
        action: Option<ScheduleCmd>,
    },
    /// What a time phrase means to pitupitu; nothing is made.
    When {
        #[arg(required = true)]
        phrase: Vec<String>,
    },
}

#[derive(clap::Args)]
struct TodoList {
    /// Open and done items.
    #[arg(long, conflicts_with = "done")]
    all: bool,
    /// Done and dropped items.
    #[arg(long)]
    done: bool,
    /// Ideas only.
    #[arg(long)]
    ideas: bool,
    /// Only the project of the current folder.
    #[arg(long)]
    here: bool,
    /// Only items with all these words.
    words: Vec<String>,
}

#[derive(Subcommand)]
enum TodoCmd {
    /// The open items (the default).
    List(TodoList),
    /// Put something on the list.
    Add {
        #[arg(required = true)]
        text: Vec<String>,
        /// An idea (something to think about) rather than something to do.
        #[arg(long)]
        idea: bool,
        /// It is about the project of the current folder.
        #[arg(long, conflicts_with = "project")]
        here: bool,
        /// It is about this project (its name or key).
        #[arg(long)]
        project: Option<String>,
    },
    /// Mark an item done (its id, or words from it).
    Done {
        #[arg(required = true)]
        item: Vec<String>,
    },
    /// Drop an item: not going to do it.
    Drop {
        #[arg(required = true)]
        item: Vec<String>,
    },
    /// Open a done or dropped item again.
    Reopen {
        #[arg(required = true)]
        item: Vec<String>,
    },
    /// Remove an item from the list for good.
    Rm {
        #[arg(required = true)]
        item: Vec<String>,
    },
}

#[derive(Subcommand)]
enum ScheduleCmd {
    /// Every reminder and schedule (the default).
    List,
    /// Start a session at a time, or again and again
    /// (`pitupitu schedule add "every weekday 9am" --place acme -- check the deploys`).
    /// Asks first, naming the time it understood.
    Add {
        /// When, quoted when it has spaces.
        when: String,
        /// The folder: a named place or a project.
        #[arg(long)]
        place: String,
        /// claude or codex (default: as a session started then would get).
        #[arg(long)]
        agent: Option<String>,
        /// The model, as the agent's CLI names it.
        #[arg(long)]
        model: Option<String>,
        /// The machine (default: this one).
        #[arg(long = "box")]
        box_name: Option<String>,
        /// A few words to know it by.
        #[arg(long)]
        title: Option<String>,
        /// Do not ask (needed when there is no terminal).
        #[arg(long)]
        yes: bool,
        /// The prompt the session starts with, after `--`.
        #[arg(last = true, required = true)]
        prompt: Vec<String>,
    },
    /// A digest of your work at a time, or again and again. Asks first.
    Digest {
        #[arg(required = true)]
        when: Vec<String>,
        /// Do not ask (needed when there is no terminal).
        #[arg(long)]
        yes: bool,
    },
    /// Pause one (its id, or words from its title).
    Pause {
        #[arg(required = true)]
        item: Vec<String>,
    },
    /// Start a paused one again; a scheduled session asks first.
    Resume {
        #[arg(required = true)]
        item: Vec<String>,
        /// Do not ask (needed when there is no terminal).
        #[arg(long)]
        yes: bool,
    },
    /// Remove one for good.
    Rm {
        #[arg(required = true)]
        item: Vec<String>,
    },
    /// Move its next time (`pitupitu schedule snooze 3f9a2c "in 2 hours"`):
    /// the id or words, then the time, quoted when it has spaces.
    Snooze {
        #[arg(num_args = 2.., required = true, value_names = ["ITEM", "WHEN"])]
        args: Vec<String>,
    },
}

#[derive(Subcommand)]
enum PrefsCmd {
    /// Print the preferences (the default).
    Show,
    /// Edit them in $VISUAL or $EDITOR.
    Edit,
    /// Replace them with a file's text (`-` reads stdin).
    Set { file: PathBuf },
    /// Remove them.
    Clear,
}

#[derive(Subcommand)]
enum BoxCmd {
    /// One line about this box ("client work, Acme").
    Note {
        #[arg(required_unless_present = "clear")]
        text: Vec<String>,
        #[arg(long)]
        clear: bool,
    },
    /// Switch this box on: pitupitu uses it again.
    On,
    /// Switch this box off: it stays linked, but pitupitu starts nothing here
    /// and does not watch its sessions until it is on again.
    Off,
    /// This box's own default agent: claude, codex, or auto (the account's).
    Agent {
        #[arg(value_parser = clap::builder::PossibleValuesParser::new(settings::AGENTS))]
        name: String,
    },
    /// Whether pitupitu reads what your agents did on this box (your
    /// prompts, the gist of their replies, which files and commands they
    /// touched, recent commits) to keep track of your projects. On by
    /// default.
    History {
        #[arg(value_parser = clap::builder::PossibleValuesParser::new(["on", "off"]))]
        state: String,
    },
    /// Rename this box: what you call it when you talk ("on the mac, …").
    Rename {
        #[arg(required = true)]
        name: Vec<String>,
    },
}

#[derive(Subcommand)]
enum PlaceCmd {
    /// Name a folder on this box (`pitupitu place add acme ~/work/acme-api`).
    Add {
        /// One or two words, as you will say them.
        name: String,
        /// The folder (made absolute).
        path: PathBuf,
    },
    /// Drop a name; the folder is untouched.
    Rm { name: String },
}

#[derive(Subcommand)]
enum SkillCmd {
    /// Print SKILL.md (same as `pitupitu --skill`).
    Print,
    /// Install it for both Claude Code (~/.claude/skills) and Codex
    /// (~/.codex/skills), even one that is not on this machine yet, and
    /// bring pitupitu's own copies up to date. A copy someone wrote
    /// themselves (without pitupitu's `managed-by` marker) is left alone.
    Install,
    /// Each copy and whether it is current, outdated, unmanaged (not
    /// pitupitu's) or missing.
    Status,
}

#[tokio::main]
async fn main() -> Result<()> {
    pitupitu::install_tls_provider();
    tracing_subscriber::fmt()
        .with_env_filter(
            tracing_subscriber::EnvFilter::try_from_env("PITUPITU_LOG")
                .unwrap_or_else(|_| "pitupitu=info,herdr=warn".into()),
        )
        .with_writer(std::io::stderr)
        .with_ansi(std::io::stderr().is_terminal())
        .init();
    let cli = Cli::parse();
    let path = cli.config.unwrap_or_else(config::default_path);
    let as_json = cli.json;
    if cli.skill {
        print!("{}", skill::text());
        return Ok(());
    }
    let Some(cmd) = cli.cmd else {
        Cli::command().print_help()?;
        return Ok(());
    };
    match cmd {
        Cmd::Setup {
            home,
            relink,
            box_name,
            no_service,
            no_browser,
            no_qr,
            linger,
            no_linger,
        } => {
            let linger = match (linger, no_linger) {
                (true, _) => Some(true),
                (_, true) => Some(false),
                _ => None,
            };
            setup(
                &path,
                home.as_deref(),
                relink,
                box_name,
                no_service,
                device::Offer {
                    open_browser: !no_browser,
                    qr: !no_qr,
                },
                linger,
            )
            .await
        }
        Cmd::Connect => connect(&Config::load(&path)?).await,
        Cmd::Status => status(&Config::load(&path)?).await,
        Cmd::Update {
            what,
            yes,
            check,
            no_restart,
        } => {
            update_cmd(UpdateArgs {
                what,
                yes,
                check,
                no_restart,
                as_json,
            })
            .await
        }
        Cmd::Uninstall => {
            match service::uninstall()? {
                Some(file) => eprintln!("removed {}", file.display()),
                None => eprintln!("no pitupitu service was installed"),
            }
            eprintln!(
                "herdr is left as it is, with its server and sessions; remove it the way it was \
                 installed if you want it gone"
            );
            Ok(())
        }
        Cmd::Prefs { action } => {
            let cfg = Config::load(&path)?;
            let changed = match action.unwrap_or(PrefsCmd::Show) {
                PrefsCmd::Show => {
                    let s = settings::get(&cfg).await?;
                    if as_json {
                        println!("{}", json!({"preferences": s["preferences"]}));
                    } else {
                        match s["preferences"].as_str() {
                            Some(p) => println!("{p}"),
                            None => {
                                eprintln!("no preferences yet; `pitupitu prefs edit` writes some")
                            }
                        }
                    }
                    return Ok(());
                }
                PrefsCmd::Edit => match settings::edit(&cfg).await? {
                    Some(s) => s,
                    None => {
                        eprintln!("unchanged");
                        return Ok(());
                    }
                },
                PrefsCmd::Set { file } => {
                    let text = settings::clean(&settings::read_text(&file)?);
                    settings::patch(&cfg, json!({"preferences": settings::text_or_null(&text)}))
                        .await?
                }
                PrefsCmd::Clear => settings::patch(&cfg, json!({"preferences": null})).await?,
            };
            done(&changed, as_json, "preferences saved");
            Ok(())
        }
        Cmd::Box { action } => {
            let cfg = Config::load(&path)?;
            if let BoxCmd::Rename { name } = &action {
                let s = settings::patch(&cfg, json!({"name": name.join(" ")})).await?;
                // The name `setup --relink` would ask for, kept in step.
                if let Some(now) = s["box"].as_str() {
                    config::set(&path, &[("cloud", "box", now)])?;
                }
                done(
                    &s,
                    as_json,
                    "renamed; the link comes back under the new name in a moment",
                );
                return Ok(());
            }
            let change = match action {
                BoxCmd::Note { text, clear } => {
                    let note = if clear { String::new() } else { text.join(" ") };
                    json!({"note": settings::text_or_null(&note)})
                }
                BoxCmd::On => json!({"enabled": true}),
                BoxCmd::Off => json!({"enabled": false}),
                BoxCmd::Agent { name } => json!({"agent": settings::agent_or_null(&name)}),
                BoxCmd::History { state } => {
                    let on = state == "on";
                    let s = settings::patch(&cfg, json!({"history": on})).await?;
                    let said = if on {
                        settings::HISTORY_SAYS
                    } else {
                        settings::HISTORY_OFF_SAYS
                    };
                    done(&s, as_json, said);
                    return Ok(());
                }
                BoxCmd::Rename { .. } => unreachable!("handled above"),
            };
            let s = settings::patch(&cfg, change).await?;
            done(&s, as_json, "saved");
            Ok(())
        }
        Cmd::Default { name, clear } => {
            let cfg = Config::load(&path)?;
            let value = if clear { Value::Null } else { json!(name) };
            let s = settings::patch(&cfg, json!({"default_box": value})).await?;
            done(&s, as_json, "saved");
            Ok(())
        }
        Cmd::Updates { mode } => {
            let cfg = Config::load(&path)?;
            let s = settings::patch(&cfg, json!({"updates": mode})).await?;
            done(&s, as_json, "saved");
            Ok(())
        }
        Cmd::Agent { name } => {
            let cfg = Config::load(&path)?;
            let s = settings::patch(
                &cfg,
                json!({"default_agent": settings::agent_or_null(&name)}),
            )
            .await?;
            done(&s, as_json, "saved");
            Ok(())
        }
        Cmd::Model {
            agent,
            model,
            clear,
        } => {
            let cfg = Config::load(&path)?;
            let value = if clear {
                Value::Null
            } else {
                json!(model.unwrap_or_default().trim().to_lowercase())
            };
            let s = settings::patch(&cfg, json!({"agent_models": {agent: value}})).await?;
            done(&s, as_json, "saved");
            Ok(())
        }
        Cmd::Place { action } => {
            let cfg = Config::load(&path)?;
            let change = match action {
                PlaceCmd::Add { name, path } => {
                    let abs = std::path::absolute(&path)
                        .map_err(|e| anyhow::anyhow!("resolving {}: {e}", path.display()))?;
                    let name = name.trim().to_lowercase();
                    json!({"places": {name: abs.to_string_lossy()}})
                }
                PlaceCmd::Rm { name } => json!({"places": {name.trim().to_lowercase(): null}}),
            };
            let s = settings::patch(&cfg, change).await?;
            done(&s, as_json, "saved");
            Ok(())
        }
        Cmd::Places => {
            let cfg = Config::load(&path)?;
            let s = settings::get(&cfg).await?;
            if as_json {
                println!("{}", json!({"places": s["places"]}));
            } else {
                settings::print_places(&s);
            }
            Ok(())
        }
        Cmd::Settings => {
            let cfg = Config::load(&path)?;
            settings::print(&settings::get(&cfg).await?, as_json);
            Ok(())
        }
        Cmd::Follow { session, off } => {
            follow_cmd(&Config::load(&path)?, &session, !off, as_json).await
        }
        Cmd::Unfollow { session } => {
            follow_cmd(&Config::load(&path)?, &session, false, as_json).await
        }
        Cmd::Show { session, on } => {
            show_cmd(&Config::load(&path)?, &session, on.as_deref(), as_json).await
        }
        Cmd::Sessions { on } => {
            let body = sessions::list(&Config::load(&path)?, on.as_deref()).await?;
            if as_json {
                println!("{body:#}");
            } else {
                print!("{}", sessions::table(&body, on.as_deref()));
            }
            Ok(())
        }
        Cmd::Skill { action } => {
            match action {
                SkillCmd::Print => print!("{}", skill::text()),
                SkillCmd::Install => {
                    let done = skill::sync(&config::home_dir(), skill::Mode::Everywhere)?;
                    if done.is_empty() {
                        eprintln!("the skill is up to date");
                    }
                    for d in done {
                        eprintln!("{}", d.line());
                    }
                }
                SkillCmd::Status => {
                    let copies = skill::status(&config::home_dir());
                    if as_json {
                        println!("{}", json!({"copies": copies}));
                    } else {
                        for c in copies {
                            let state = serde_json::to_value(c.state)?;
                            println!("{:<9} {}", state.as_str().unwrap_or(""), c.path.display());
                        }
                    }
                }
            }
            Ok(())
        }
        Cmd::Todo { action, list } => {
            let action = action.unwrap_or(TodoCmd::List(list));
            plans(&Config::load(&path)?, Plan::Todo(action), as_json).await
        }
        Cmd::Idea {
            text,
            here,
            project,
        } => {
            let add = TodoCmd::Add {
                text,
                idea: true,
                here,
                project,
            };
            plans(&Config::load(&path)?, Plan::Todo(add), as_json).await
        }
        Cmd::Remind { when, text, todo } => {
            plans(
                &Config::load(&path)?,
                Plan::Remind { when, text, todo },
                as_json,
            )
            .await
        }
        Cmd::Schedule { action } => {
            let action = action.unwrap_or(ScheduleCmd::List);
            plans(&Config::load(&path)?, Plan::Schedule(action), as_json).await
        }
        Cmd::When { phrase } => {
            plans(&Config::load(&path)?, Plan::When(phrase.join(" ")), as_json).await
        }
    }
}

/// The list's commands, which share how they fail.
enum Plan {
    Todo(TodoCmd),
    Remind {
        when: String,
        text: Vec<String>,
        todo: Option<String>,
    },
    Schedule(ScheduleCmd),
    When(String),
}

/// Exit 2: pitupitu could not tell which item was meant, or there is no
/// terminal to ask on.
fn exit_unsure(said: &str) -> ! {
    eprintln!("{}", said.trim_end());
    std::process::exit(2);
}

/// Run one of the list's commands. What the cloud refuses is printed in
/// its own words (exit 1; exit 2 when an id matched more than one item).
async fn plans(cfg: &Config, plan: Plan, as_json: bool) -> Result<()> {
    let r = match plan {
        Plan::Todo(c) => todo_cmd(cfg, c, as_json).await,
        Plan::Remind { when, text, todo } => remind_cmd(cfg, when, text, todo, as_json).await,
        Plan::Schedule(c) => schedule_cmd(cfg, c, as_json).await,
        Plan::When(phrase) => {
            let body = list::when(cfg, &phrase, None).await;
            body.map(|b| {
                if as_json {
                    println!("{b:#}");
                } else {
                    println!("{}", b["words"].as_str().unwrap_or(""));
                }
            })
        }
    };
    let Err(e) = r else {
        return Ok(());
    };
    match e.downcast_ref::<list::Refused>() {
        Some(r) if r.kind == "ambiguous" => {
            let mut said = r.message.clone();
            for m in &r.matches {
                said.push_str(&format!("\n  {m}"));
            }
            exit_unsure(&said)
        }
        Some(r) => {
            eprintln!("{}", r.message);
            std::process::exit(1);
        }
        None => Err(e),
    }
}

/// The text a command was given, as one line.
fn text_of(words: &[String]) -> String {
    words.join(" ").trim().to_string()
}

/// The JSON body, or a line for a person.
fn show(body: &Value, as_json: bool, line: impl FnOnce(&Value) -> String) {
    if as_json {
        println!("{body:#}");
    } else {
        println!("{}", line(body));
    }
}

async fn todo_cmd(cfg: &Config, cmd: TodoCmd, as_json: bool) -> Result<()> {
    let (item, status, done_word) = match cmd {
        TodoCmd::List(l) => {
            let status = if l.all {
                "all"
            } else if l.done {
                "done"
            } else {
                "open"
            };
            let mut q = vec![("status", status.to_string())];
            if l.ideas {
                q.push(("kind", "idea".to_string()));
            }
            if l.here {
                q.extend(list::Here::current()?.query());
            }
            let words = text_of(&l.words);
            if !words.is_empty() {
                q.push(("q", words));
            }
            let body = list::todos(cfg, &q).await?;
            if as_json {
                println!("{body:#}");
            } else {
                print!("{}", list::todo_table(&body));
            }
            return Ok(());
        }
        TodoCmd::Add {
            text,
            idea,
            here,
            project,
        } => {
            let mut b = serde_json::Map::new();
            b.insert("text".into(), json!(text_of(&text)));
            b.insert("kind".into(), json!(if idea { "idea" } else { "todo" }));
            if let Some(p) = project {
                b.insert("project".into(), json!(p));
            }
            if here {
                list::Here::current()?.fields(&mut b);
            }
            b.insert("via".into(), json!(list::via()));
            let t = list::add_todo(cfg, &Value::Object(b)).await?;
            show(&t, as_json, |t| {
                format!(
                    "Added {}: {}",
                    list::short(t),
                    t["text"].as_str().unwrap_or("")
                )
            });
            return Ok(());
        }
        TodoCmd::Done { item } => (item, Some("done"), "Done"),
        TodoCmd::Drop { item } => (item, Some("dropped"), "Dropped"),
        TodoCmd::Reopen { item } => (item, Some("open"), "Reopened"),
        TodoCmd::Rm { item } => (item, None, "Removed"),
    };
    // Words are matched among the open items (`reopen`: the done ones),
    // an id among all of them.
    let query = text_of(&item);
    let all = list::todo_rows(&list::todos(cfg, &[("status", "all".into())]).await?);
    let reopening = status == Some("open");
    let eligible = |t: &Value| (t["status"] == "open") != reopening;
    let (id, known) = match list::pick(&all, &query, "text", eligible) {
        list::Pick::One(t) => (t["id"].as_str().unwrap_or_default().to_string(), Some(t)),
        list::Pick::Id(id) => (id, None),
        list::Pick::None => exit_unsure(&format!(
            "Nothing on the list matches \"{query}\"; `pitupitu todo{}` lists them.",
            if reopening { " --done" } else { "" }
        )),
        list::Pick::Many(hits) => exit_unsure(&format!(
            "\"{query}\" matches more than one item; name it by more of its words or by its id:\n{}",
            list::choices(&hits, "text")
        )),
    };
    let body = match status {
        Some(s) => list::change_todo(cfg, &id, &json!({"status": s})).await?,
        None => {
            list::remove_todo(cfg, &id).await?;
            json!({"removed": known.map_or(id.clone(), |t| t["id"].as_str().unwrap_or("").to_string())})
        }
    };
    let shown = if body["id"].is_string() {
        &body
    } else {
        known.unwrap_or(&body)
    };
    show(&body, as_json, |_| {
        let short = if shown["id"].is_string() {
            list::short(shown)
        } else {
            id.clone()
        };
        match shown["text"].as_str() {
            Some(t) => format!("{done_word} {short}: {t}"),
            None => format!("{done_word} {short}."),
        }
    });
    Ok(())
}

async fn remind_cmd(
    cfg: &Config,
    when: String,
    text: Vec<String>,
    todo: Option<String>,
    as_json: bool,
) -> Result<()> {
    let text = text_of(&text);
    let mut b =
        json!({"when": when, "action": {"kind": "remind", "text": text}, "via": list::via()});
    if let Some(t) = todo {
        b["todo"] = json!(t);
    }
    let a = list::add_automation(cfg, &b).await?;
    show(&a, as_json, |a| {
        format!(
            "Reminder {}: {}: {text}",
            list::short(a),
            a["words"].as_str().unwrap_or("")
        )
    });
    Ok(())
}

/// Before a session or digest is scheduled: `--yes`, else the person's
/// answer at a terminal. Without either, exit 2.
fn agreed(yes: bool, question: impl FnOnce() -> Option<String>, cmd: &str) -> bool {
    if yes {
        return true;
    }
    if !std::io::stdin().is_terminal() {
        exit_unsure(&format!(
            "No terminal to ask on: read the time back to the person and, once they said yes, \
             run it again with --yes ({cmd} … --yes)."
        ));
    }
    match question() {
        Some(q) => ask_yes(&q, false),
        None => false,
    }
}

async fn schedule_cmd(cfg: &Config, cmd: ScheduleCmd, as_json: bool) -> Result<()> {
    match cmd {
        ScheduleCmd::List => {
            let body = list::automations(cfg).await?;
            if as_json {
                println!("{body:#}");
            } else {
                print!("{}", list::automation_table(&body));
            }
        }
        ScheduleCmd::Add {
            when,
            place,
            agent,
            model,
            box_name,
            title,
            yes,
            prompt,
        } => {
            let agent = agent.map(|a| a.trim().to_lowercase());
            let shown_box = box_name.clone().unwrap_or_else(|| cfg.box_name());
            let prompt = text_of(&prompt);
            // Asked before anything is made: the time as pitupitu read it.
            let mut asked = None;
            if !yes && std::io::stdin().is_terminal() {
                let w = list::when(cfg, &when, Some("start_session")).await?;
                asked = Some(list::session_question(
                    agent.as_deref(),
                    &place,
                    &shown_box,
                    w["words"].as_str().unwrap_or(&when),
                ));
                eprintln!("  It starts with: {prompt}");
            }
            if !agreed(yes, || asked, "pitupitu schedule add") {
                eprintln!("Nothing scheduled.");
                return Ok(());
            }
            let mut action = json!({"kind": "start_session", "place": place, "prompt": prompt});
            for (k, v) in [("box", box_name), ("agent", agent), ("model", model)] {
                if let Some(v) = v {
                    action[k] = json!(v);
                }
            }
            let mut b = json!({"when": when, "action": action, "via": list::via()});
            if let Some(t) = title {
                b["title"] = json!(t);
            }
            if let Some(p) = std::env::var(sessions::PANE_ENV)
                .ok()
                .filter(|p| !p.is_empty())
            {
                b["pane"] = json!(p);
            }
            let a = list::add_automation(cfg, &b).await?;
            show(&a, as_json, |a| {
                format!("Scheduled {}", list::automation_line(a))
            });
        }
        ScheduleCmd::Digest { when, yes } => {
            let when = text_of(&when);
            let mut asked = None;
            if !yes && std::io::stdin().is_terminal() {
                let w = list::when(cfg, &when, Some("digest")).await?;
                asked = Some(list::digest_question(w["words"].as_str().unwrap_or(&when)));
            }
            if !agreed(yes, || asked, "pitupitu schedule digest") {
                eprintln!("Nothing scheduled.");
                return Ok(());
            }
            let b = json!({"when": when, "action": {"kind": "digest"}, "via": list::via()});
            let a = list::add_automation(cfg, &b).await?;
            show(&a, as_json, |a| {
                format!("Scheduled {}", list::automation_line(a))
            });
        }
        ScheduleCmd::Pause { item } => {
            let (id, _) = pick_automation(cfg, &text_of(&item), |a| a["enabled"] != false).await?;
            let a = list::change_automation(cfg, &id, &json!({"enabled": false})).await?;
            show(&a, as_json, |a| {
                format!("Paused {}", list::automation_line(a))
            });
        }
        ScheduleCmd::Resume { item, yes } => {
            let (id, known) =
                pick_automation(cfg, &text_of(&item), |a| a["enabled"] == false).await?;
            let session = known
                .as_ref()
                .is_some_and(|a| a["action"]["kind"] == "start_session");
            if session {
                let a = known.as_ref().expect("known");
                let question = || {
                    Some(list::session_question(
                        a["action"]["agent"].as_str(),
                        a["action"]["place"].as_str().unwrap_or("?"),
                        a["action"]["box"].as_str().unwrap_or("?"),
                        a["words"].as_str().unwrap_or(""),
                    ))
                };
                if !agreed(yes, question, "pitupitu schedule resume") {
                    eprintln!("Left paused.");
                    return Ok(());
                }
            }
            let a = list::change_automation(cfg, &id, &json!({"enabled": true})).await?;
            show(&a, as_json, |a| {
                format!("Resumed {}", list::automation_line(a))
            });
        }
        ScheduleCmd::Rm { item } => {
            let (id, known) = pick_automation(cfg, &text_of(&item), |_| true).await?;
            list::remove_automation(cfg, &id).await?;
            let body =
                json!({"removed": known.as_ref().and_then(|a| a["id"].as_str()).unwrap_or(&id)});
            show(&body, as_json, |_| match &known {
                Some(a) => format!("Removed {}", list::automation_line(a)),
                None => format!("Removed {id}."),
            });
        }
        ScheduleCmd::Snooze { mut args } => {
            let when = args.pop().unwrap_or_default();
            let (id, _) = pick_automation(cfg, &text_of(&args), |a| a["enabled"] != false).await?;
            let a = list::change_automation(cfg, &id, &json!({"snooze": when})).await?;
            show(&a, as_json, |a| {
                format!("Snoozed {}", list::automation_line(a))
            });
        }
    }
    Ok(())
}

/// The schedule an `<id | words>` names: an id among all, words from the
/// titles of those `eligible` keeps. Exits 2 when that is not one.
async fn pick_automation(
    cfg: &Config,
    query: &str,
    eligible: impl Fn(&Value) -> bool,
) -> Result<(String, Option<Value>)> {
    let all = list::automation_rows(&list::automations(cfg).await?);
    Ok(match list::pick(&all, query, "title", eligible) {
        list::Pick::One(a) => (
            a["id"].as_str().unwrap_or_default().to_string(),
            Some(a.clone()),
        ),
        list::Pick::Id(id) => (id, None),
        list::Pick::None => exit_unsure(&format!(
            "No reminder or schedule matches \"{query}\"; `pitupitu schedule` lists them."
        )),
        list::Pick::Many(hits) => exit_unsure(&format!(
            "\"{query}\" matches more than one; name it by more of its title or by its id:\n{}",
            list::choices(&hits, "title")
        )),
    })
}

/// `pitupitu follow` / `unfollow`: the session named, or the one this
/// runs in. Exits 2 when it cannot tell which session is meant.
/// The session `words` name on this box or the box `on`, as its pane id
/// and title; with no words, the session this runs in. Exits 2 when it
/// cannot tell which is meant.
async fn pick_session(
    cfg: &Config,
    command: &str,
    words: &[String],
    on: Option<&str>,
) -> Result<(String, String)> {
    let query = words.join(" ");
    if query.trim().is_empty() {
        if let Some(b) = on {
            eprintln!("Name the session on {b}: pitupitu {command} <title> --box {b}");
            std::process::exit(2);
        }
        let Some(pane) = std::env::var(sessions::PANE_ENV)
            .ok()
            .filter(|p| !p.is_empty())
        else {
            eprintln!("{}", sessions::not_in_herdr(command));
            std::process::exit(2);
        };
        // The title is only for the line printed; the pane is enough.
        let title = match sessions::list(cfg, None).await {
            Ok(body) => match sessions::find(&body, &pane) {
                sessions::Found::One(s) => sessions::title(s),
                _ => pane.clone(),
            },
            Err(_) => pane.clone(),
        };
        return Ok((pane, title));
    }
    let body = sessions::list(cfg, on).await?;
    match sessions::find(&body, &query) {
        sessions::Found::One(s) => Ok((
            s["key"].as_str().unwrap_or_default().to_string(),
            sessions::title(s),
        )),
        sessions::Found::None => {
            match on {
                Some(b) => eprintln!(
                    "No session on {b} matches \"{query}\"; `pitupitu sessions --box {b}` lists them."
                ),
                None => eprintln!(
                    "No session on this box matches \"{query}\"; `pitupitu sessions` lists them."
                ),
            }
            std::process::exit(2);
        }
        sessions::Found::Many(hits) => {
            eprintln!(
                "\"{query}\" matches more than one session; name one by more of its title \
                 or by its id:\n{}",
                sessions::choices(&hits)
            );
            std::process::exit(2);
        }
    }
}

async fn show_cmd(cfg: &Config, words: &[String], on: Option<&str>, as_json: bool) -> Result<()> {
    let (key, title) = pick_session(cfg, "show", words, on).await?;
    let shown = sessions::show(cfg, &key, on).await?;
    let shown_on = shown["box"].as_str().unwrap_or("its machine");
    if as_json {
        println!("{}", json!({"key": key, "title": title, "box": shown_on}));
    } else {
        println!("{}", sessions::shown(&title, shown_on));
    }
    Ok(())
}

async fn follow_cmd(cfg: &Config, words: &[String], on: bool, as_json: bool) -> Result<()> {
    let command = if on { "follow" } else { "unfollow" };
    let (key, title) = pick_session(cfg, command, words, None).await?;
    sessions::follow(cfg, &key, on).await?;
    if as_json {
        println!("{}", json!({"key": key, "title": title, "followed": on}));
    } else {
        println!("{}", sessions::said(&title, on));
    }
    Ok(())
}

/// After a change: the settings as they now are.
fn done(settings: &Value, as_json: bool, what: &str) {
    if as_json {
        settings::print(settings, true);
    } else {
        eprintln!("{what}");
        settings::print(settings, false);
    }
}

async fn connect(cfg: &Config) -> Result<()> {
    mac_folders::answer_if_asked(&cfg.path);
    service::restart_when_replaced();
    // The skill as this version has it, for the agents' own copies; an
    // update restarts the service, so this is also how one reaches them.
    match skill::sync(&config::home_dir(), skill::Mode::Refresh) {
        Ok(done) => {
            for d in done {
                tracing::info!("skill: {}", d.line());
            }
        }
        Err(e) => tracing::warn!("skill: could not refresh: {e:#}"),
    }
    let Some(api_key) = cfg.api_key.clone() else {
        bail!("this box is not signed in; run `pitupitu setup`");
    };
    let home = cfg.home.clone().unwrap_or_else(config::default_home);
    let herdr = herdr_box::cli();
    match herdr_box::status(&herdr).await {
        Some(s) if s.running => tracing::info!(version = %s.version, "herdr is running"),
        Some(s) => tracing::warn!(
            version = %s.version,
            "herdr is not running: {}; pitupitu connects as soon as it is",
            herdr_box::OPEN_HINT
        ),
        None => tracing::warn!(
            "herdr is not installed: pitupitu runs your agents in herdr; install it with `{}` \
             (or `pitupitu setup`), then {}",
            herdr_box::INSTALL_COMMAND,
            herdr_box::OPEN_HINT
        ),
    }
    let available = inventory::available().await;
    let link = link::Link {
        url: cfg.box_url(),
        api_key,
        box_name: cfg.box_name(),
        home,
        host: Arc::new(herdr.clone()),
        jobs: Arc::new(Mutex::new(jobs::Jobs::new(
            herdr.session().map(str::to_string),
        ))),
        herdr: Some(herdr),
        available,
        history: Some(config::home_dir()),
        state_dir: config::state_dir(),
        ping_timeout: link::PING_TIMEOUT,
        updates: true,
        releases: Default::default(),
    };
    tokio::select! {
        r = link.run() => r,
        _ = shutdown() => Ok(()),
    }
}

async fn shutdown() {
    #[cfg(unix)]
    {
        use tokio::signal::unix::{signal, SignalKind};
        let mut term = signal(SignalKind::terminate()).expect("signal handler");
        tokio::select! {
            _ = term.recv() => {}
            _ = tokio::signal::ctrl_c() => {}
        }
    }
    #[cfg(not(unix))]
    let _ = tokio::signal::ctrl_c().await;
}

fn ask(question: &str, default: &str) -> String {
    if !std::io::stdin().is_terminal() {
        return default.to_string();
    }
    eprint!("  {question} [{default}]: ");
    let line = read_answer();
    if line.is_empty() {
        default.to_string()
    } else {
        line
    }
}

/// A yes/no question, `[Y/n]` or `[y/N]`: Enter gives the default.
/// Without a terminal it is the default too.
fn ask_yes(question: &str, default: bool) -> bool {
    if !std::io::stdin().is_terminal() {
        return default;
    }
    eprint!("  {question} [{}] ", if default { "Y/n" } else { "y/N" });
    yes(&read_answer(), default)
}

fn read_answer() -> String {
    let _ = std::io::stderr().flush();
    let mut line = String::new();
    let _ = std::io::stdin().lock().read_line(&mut line);
    line.trim().to_string()
}

/// An answer to [`ask_yes`]: empty is the default, else whether it starts with y.
fn yes(answer: &str, default: bool) -> bool {
    match answer.trim() {
        "" => default,
        a => a.to_lowercase().starts_with('y'),
    }
}

async fn setup(
    path: &std::path::Path,
    home: Option<&str>,
    relink: bool,
    box_name: Option<String>,
    no_service: bool,
    offer: device::Offer,
    linger: Option<bool>,
) -> Result<()> {
    let cfg = Config::load(path)?;

    // 1. The key.
    let mut linked = None;
    if let (Some(key), false) = (&cfg.api_key, relink) {
        match device::me(&cfg.cloud_url, key).await {
            Ok(me) => linked = Some(me),
            Err(device::MeError::Rejected) => {
                eprintln!("  this machine's sign-in no longer works; signing in again")
            }
            Err(e) => bail!("{e}"),
        }
    }
    match linked {
        Some(me) => eprintln!(
            "  already signed in as {}; this machine is called \"{}\"",
            me.email, me.box_name
        ),
        None => {
            let name = box_name.unwrap_or_else(|| cfg.box_name());
            let issued = device::login(&cfg.cloud_url, &name, offer).await?;
            let mut entries = vec![
                ("cloud", "api_key", issued.api_key.as_str()),
                ("cloud", "box", issued.box_name.as_str()),
            ];
            if cfg.cloud_url != config::DEFAULT_CLOUD_URL {
                entries.push(("cloud", "url", cfg.cloud_url.as_str()));
            }
            config::set(path, &entries)?;
            eprintln!();
            eprintln!(
                "  signed in as {}; this machine is called \"{}\"",
                issued.email, issued.box_name
            );
        }
    }

    // 2. The home folder.
    let current = cfg.home.clone().unwrap_or_else(config::default_home);
    let home = match home {
        Some(h) => config::expand(h),
        None => {
            if std::io::stdin().is_terminal() {
                eprintln!();
                eprintln!(
                    "  pitupitu keeps its own files in one folder, and quick jobs that belong \
                     to no project run there"
                );
            }
            config::expand(&ask(
                "Folder (press Enter to use this one)",
                &current.display().to_string(),
            ))
        }
    };
    for created in home::ensure(&home)? {
        eprintln!("  made the folder {created}");
    }
    config::set(path, &[("home", "path", &home.display().to_string())])?;
    eprintln!("  pitupitu's folder: {}", home.display());

    // 3. The skill: offered once to a person at a terminal; once there,
    // written for the agents on this machine and kept up to date.
    // The agent CLIs on PATH, for what setup says and the agent question.
    let found = inventory::available().await;
    let installed: Vec<&str> = found.iter().map(|a| a.kind.as_str()).collect();
    let user_home = config::home_dir();
    let offered = skill::any_installed(&user_home);
    let terminal = std::io::stdin().is_terminal();
    let wanted = offered
        || terminal && {
            eprintln!();
            ask_yes(
                "Let your coding agents change pitupitu's settings for you? (installs a skill)",
                true,
            )
        };
    if wanted {
        match skill::sync(&user_home, skill::Mode::Install) {
            Ok(done) if done.is_empty() && !offered => {
                if !installed.is_empty() {
                    eprintln!(
                        "  your coding agents have not been used on this machine yet; once \
                         one has, run: pitupitu skill install"
                    )
                } else {
                    eprintln!(
                        "  no coding agent on this machine yet; once there is, run: pitupitu \
                         skill install"
                    )
                }
            }
            Ok(done) => {
                for d in done {
                    eprintln!("  {}", d.line());
                }
            }
            Err(e) => eprintln!("  could not install the skill: {e:#}"),
        }
    } else if !terminal {
        eprintln!(
            "  to let Claude Code and Codex change pitupitu's settings for you, run: \
             pitupitu skill install"
        );
    }

    // 4. The default agent: asked only when both are here and the
    // account has none yet.
    setup_default_agent(path, terminal, &installed).await;

    // 5. History: on by default, said in one line, not asked.
    eprintln!();
    eprintln!("  {}", settings::HISTORY_SAYS);

    // 6. herdr, which runs the agents.
    let herdr = setup_herdr(terminal).await;

    // 7. The service.
    if !no_service {
        offer_linger(path, linger)?;
    }
    eprintln!();
    if no_service {
        eprintln!("  to connect this machine, run: pitupitu connect (and keep it open)");
    } else {
        // macOS asks before the box agent reads projects in these folders: asked
        // now, by the service as it starts, while someone is here to answer.
        let ask_folders = cfg!(target_os = "macos") && mac_folders::request(path).is_ok();
        let installed = service::install(path)?;
        eprintln!(
            "  pitupitu is running now and starts by itself when you log in ({})",
            installed.kind
        );
        eprintln!("  to read its log: {}", installed.logs);
        if ask_folders {
            setup_mac_folders(path);
        }
    }

    // 8. herdr's server, which is the person's: asked for last, so the
    // service is already there to connect the moment it answers.
    let running = match &herdr {
        Some(cli) => wait_for_herdr(cli, terminal).await,
        None => false,
    };
    eprintln!();
    match (&herdr, running) {
        (None, _) => eprintln!(
            "  one thing left: install herdr ({}, or see https://herdr.dev/tui), run \
             pitupitu setup again, then {}",
            herdr_box::INSTALL_COMMAND,
            herdr_box::OPEN_HINT
        ),
        (Some(_), false) => eprintln!("  one thing left: {}", herdr_box::OPEN_HINT),
        // Another cloud (a local gateway) has its own site, which the box
        // does not know.
        (Some(_), true) if cfg.cloud_url == config::DEFAULT_CLOUD_URL => eprintln!(
            "  all set; now open the iPhone or Android app, or https://pitupitu.chat/app in any browser"
        ),
        (Some(_), true) => eprintln!("  all set"),
    }
    Ok(())
}

/// How long setup waits for the person to open herdr, at most.
const HERDR_WAIT: std::time::Duration = std::time::Duration::from_secs(300);

/// Whether herdr's server answers; when it does not, ask the person to
/// open herdr and, at a terminal, wait for it (once a second, until
/// [`HERDR_WAIT`] or Enter). The box never starts a server itself.
async fn wait_for_herdr(cli: &HerdrCli, terminal: bool) -> bool {
    use herdr::AgentHost;
    eprintln!();
    let running = cli.list_agents().await.is_ok();
    if !running {
        eprintln!(
            "  herdr is not running. Open another terminal window or tab, run `herdr` there \
             and leave it open; pitupitu drives your agents there."
        );
    }
    let running = running
        || terminal && {
            eprintln!("  waiting for herdr (press Enter to skip)");
            // A line typed now ends the wait; the reader is left behind when
            // herdr comes up first, which is fine: nothing reads stdin after.
            let (tx, mut rx) = tokio::sync::mpsc::channel::<()>(1);
            std::thread::spawn(move || {
                let mut line = String::new();
                let _ = std::io::stdin().lock().read_line(&mut line);
                let _ = tx.blocking_send(());
            });
            let end = tokio::time::Instant::now() + HERDR_WAIT;
            let mut tick = tokio::time::interval(std::time::Duration::from_secs(1));
            loop {
                tokio::select! {
                    _ = tick.tick() => {
                        if cli.list_agents().await.is_ok() {
                            break true;
                        }
                        if tokio::time::Instant::now() >= end {
                            break false;
                        }
                    }
                    _ = rx.recv() => break false,
                }
            }
        };
    if running {
        eprintln!("  herdr is running; open it any time to see your agents as your phone does");
    }
    eprintln!(
        "  pitupitu reaches your agents only while herdr is open. To have it open after a \
         restart, you can set your terminal app to run `herdr` when it starts; pitupitu \
         never does that for you."
    );
    running
}

/// With both Claude Code and Codex on this machine and no default agent on
/// the account, ask the person which one pitupitu starts when they don't
/// say, and save it as the account's default (`pitupitu agent`). Enter is
/// Claude Code. A failure to reach the cloud is said and setup goes on.
async fn setup_default_agent(path: &std::path::Path, terminal: bool, installed: &[&str]) {
    if !terminal || installed.len() < 2 {
        return;
    }
    let cfg = match Config::load(path) {
        Ok(c) => c,
        Err(e) => {
            eprintln!("  could not read the settings: {e:#}");
            return;
        }
    };
    let current = match settings::get(&cfg).await {
        Ok(s) => s,
        Err(e) => {
            eprintln!("  could not read your settings from pitupitu: {e:#}");
            return;
        }
    };
    if !settings::ask_default_agent(terminal, installed, &current["default_agent"]) {
        return;
    }
    let profiles = pitupitu::harness::profiles();
    let options: Vec<(&str, String)> = installed
        .iter()
        .map(|k| {
            let name = profiles
                .iter()
                .find(|p| p.kind == *k)
                .map(|p| p.name())
                .unwrap_or_else(|| k.to_string());
            (*k, name)
        })
        .collect();
    eprintln!();
    eprintln!("  This machine has several coding agents.");
    eprintln!("  Which one should pitupitu use when you don't say? You can still ask for any");
    eprintln!("  of them by name.");
    for (i, (_, name)) in options.iter().enumerate() {
        eprintln!("    {}. {name}", i + 1);
    }
    let agent = loop {
        eprint!(
            "  Type a number from 1 to {} (press Enter to decide later): ",
            options.len()
        );
        if let Some(a) = settings::default_agent_answer(&read_answer(), &options) {
            break a;
        }
        eprintln!("  Type a number from 1 to {}.", options.len());
    };
    let Some(agent) = agent else {
        eprintln!(
            "  pitupitu will ask the first time it matters; to set it: pitupitu agent <name>"
        );
        return;
    };
    let name = options
        .iter()
        .find(|(k, _)| *k == agent)
        .map(|(_, n)| n.clone())
        .unwrap_or_else(|| agent.to_string());
    match settings::patch(&cfg, json!({"default_agent": agent})).await {
        Ok(_) => eprintln!("  pitupitu will use {name}; to change it later: pitupitu agent <name>"),
        Err(e) => eprintln!("  could not save it: {e:#}; to set it later: pitupitu agent {agent}"),
    }
}

/// herdr is how pitupitu runs agents. When it is missing the person is
/// told what it is and asked whether to install it now, with herdr's own
/// installer (without a terminal it is not installed, and setup ends with
/// the command). Then herdr's integrations for the agents found here, so
/// herdr resumes their sessions after it restarts. Failures are said and
/// setup goes on. Returns herdr, when it is installed.
async fn setup_herdr(terminal: bool) -> Option<HerdrCli> {
    let bin = match herdr_box::find_binary() {
        Some(b) => b,
        None => {
            eprintln!();
            eprintln!(
                "  pitupitu runs your coding agents in herdr, a terminal app (Herdr TUI) that \
                 keeps them running and shows them on this machine as your phone sees them"
            );
            if !terminal || !ask_yes("Install herdr now?", true) {
                return None;
            }
            match herdr_box::install() {
                Ok(b) => {
                    eprintln!("  herdr is installed ({})", b.display());
                    b
                }
                Err(e) => {
                    eprintln!("  herdr could not be installed ({e:#})");
                    eprintln!(
                        "  install Herdr TUI from https://herdr.dev/tui (the desktop app is a \
                         different program), then run pitupitu setup again"
                    );
                    return None;
                }
            }
        }
    };
    let mut cli = HerdrCli::with_binary(bin.display().to_string());
    if let Some(session) = HerdrCli::new().session() {
        cli = cli.with_session(session);
    }
    let mut said = false;
    // The profiles the cloud sent last, when the service has linked before.
    pitupitu::harness::load(&pitupitu::config::state_dir());
    for profile in pitupitu::harness::profiles() {
        let Some(integration) = profile.integration.as_deref() else {
            continue;
        };
        if herdr_box::on_path(&profile.command).is_none() {
            continue;
        }
        let name = profile.name();
        if !std::mem::replace(&mut said, true) {
            eprintln!();
        }
        match cli.integration_install(integration).await {
            Ok(_) => eprintln!(
                "  {name} sessions will come back after a restart (herdr integration installed)"
            ),
            Err(e) => eprintln!(
                "  {name} sessions may not come back after a restart (herdr integration: {e})"
            ),
        }
    }
    Some(cli)
}

/// Waits for the service to have opened the folders macOS guards, which
/// is when the Mac asks the person, and says what was allowed.
fn setup_mac_folders(path: &std::path::Path) {
    eprintln!();
    eprintln!(
        "  your Mac may now ask whether pitupitu can open your Desktop, Documents, Downloads \
         and iCloud Drive; click Allow, so pitupitu can follow your projects there (their \
         folders and git history)"
    );
    let limit = if std::io::stdin().is_terminal() {
        std::time::Duration::from_secs(120)
    } else {
        std::time::Duration::from_secs(15)
    };
    match mac_folders::wait(path, limit) {
        Some(found) if found.is_empty() => {}
        Some(found) => eprintln!("  folders: {}", mac_folders::summary(&found)),
        None => eprintln!(
            "  no answer yet; if your Mac asks later, click Allow (to change it: {})",
            mac_folders::SETTINGS
        ),
    }
}

/// On Linux, user services stop at logout unless lingering is on:
/// asked once (yes by default), `--linger` or `--no-linger` decide for a
/// script, and without a terminal it is only mentioned.
fn offer_linger(path: &std::path::Path, choice: Option<bool>) -> Result<()> {
    let Some(user) = service::linger_off() else {
        return Ok(());
    };
    let yes = match choice {
        Some(c) => c,
        None if config::get(path, "setup", "linger_offered").is_some() => return Ok(()),
        None if !std::io::stdin().is_terminal() => {
            eprintln!();
            eprintln!(
                "  to keep pitupitu working while you are logged out, run: loginctl enable-linger {user}"
            );
            return Ok(());
        }
        None => {
            eprintln!();
            eprintln!(
                "  pitupitu can stay linked while you are logged out, so your phone still sees \
                 this machine, and it links again by itself after a restart; your agents run \
                 only while herdr is open"
            );
            let answer = ask_yes("Keep it running while you are logged out?", true);
            config::set(path, &[("setup", "linger_offered", "yes")])?;
            if !answer {
                eprintln!(
                    "  ok, it runs only while you are logged in (to change that later: \
                     loginctl enable-linger {user})"
                );
            }
            answer
        }
    };
    if yes {
        match service::enable_linger(&user) {
            Ok(()) => eprintln!("  ok, it keeps running while you are logged out"),
            Err(e) => eprintln!(
                "  could not turn that on ({e:#}); you can do it later with: \
                 loginctl enable-linger {user}"
            ),
        }
    }
    Ok(())
}

/// What `pitupitu update` was asked for.
struct UpdateArgs {
    what: String,
    yes: bool,
    check: bool,
    no_restart: bool,
    as_json: bool,
}

/// `pitupitu update [box|herdr|all]`: never silent, never unasked. What
/// would change and what is running are shown first; the person says yes
/// every time (or `--yes` for a script).
async fn update_cmd(a: UpdateArgs) -> Result<()> {
    let mut out = serde_json::Map::new();
    let mut failed = None;
    // herdr first: the box agent's own update ends with its restart.
    if a.what == "herdr" || a.what == "all" {
        match update_herdr(&a).await {
            Ok(v) => {
                out.insert("herdr".into(), v);
            }
            Err(e) => failed = Some(e),
        }
    }
    if a.what == "box" || a.what == "all" {
        match update_box(&a).await {
            Ok(v) => {
                out.insert("box".into(), v);
            }
            Err(e) => failed = failed.or(Some(e)),
        }
    }
    if a.as_json {
        let v = match (a.what.as_str(), out.len()) {
            ("all", _) | (_, 0) => Value::Object(out),
            _ => out.into_iter().next().map(|(_, v)| v).unwrap_or_default(),
        };
        println!("{v}");
    }
    match failed {
        Some(e) => Err(e),
        None => Ok(()),
    }
}

/// Text for a person; nothing when `--json` is printing instead.
macro_rules! say {
    ($a:expr, $($t:tt)*) => {
        if !$a.as_json {
            println!($($t)*);
        }
    };
}

/// The answer to "update now?", or `--yes`. Without a terminal and
/// without `--yes`, nothing is updated.
fn confirmed(a: &UpdateArgs, cmd: &str) -> Result<bool> {
    if a.yes {
        return Ok(true);
    }
    if !std::io::stdin().is_terminal() {
        bail!("no terminal to ask on; run `{cmd} --yes` to update without asking");
    }
    let answer = ask("update now? y/n", "n");
    if answer.to_lowercase().starts_with('y') {
        Ok(true)
    } else {
        eprintln!("not updated");
        Ok(false)
    }
}

/// The sessions in herdr right now, one line each, for the question.
async fn running_in_herdr(a: &UpdateArgs) {
    use herdr::AgentHost;
    let agents = HerdrCli::new().list_agents().await.unwrap_or_default();
    say!(
        a,
        "running now: {} session{} in herdr",
        agents.len(),
        if agents.len() == 1 { "" } else { "s" }
    );
    for ag in agents.iter().take(10) {
        say!(
            a,
            "  {} ({}, {}) in {}",
            ag.target(),
            ag.agent,
            ag.agent_status,
            ag.cwd.display()
        );
    }
}

async fn update_box(a: &UpdateArgs) -> Result<Value> {
    let c = update::check_box()
        .await
        .map_err(|e| anyhow::anyhow!("{e}"))?;
    let newer = c.newer();
    if a.check {
        if newer {
            say!(a, "pitupitu {} -> {}", c.current, c.latest);
            say!(a, "release notes: {}", update::notes_url(&c.latest));
            say!(a, "run `pitupitu update` to install it");
        } else {
            say!(a, "pitupitu {} is the newest release", c.current);
        }
        return Ok(
            json!({"current": c.current, "latest": c.latest, "update_available": newer, "install": c.install}),
        );
    }
    if !newer {
        say!(a, "pitupitu {} is the newest release", c.current);
        return Ok(json!({"what": "box", "current": c.current, "nothing_to_update": true}));
    }
    say!(a, "pitupitu {} -> {}", c.current, c.latest);
    say!(a, "release notes: {}", update::notes_url(&c.latest));
    say!(a, "binary: {}", c.exe.display());
    if c.install == "brew" {
        say!(
            a,
            "installed with Homebrew: updated with `brew upgrade pitupitu`"
        );
    }
    running_in_herdr(a).await;
    say!(
        a,
        "they keep running: herdr is a separate program; only the box agent restarts, and its \
         link to pitupitu cloud drops for a few seconds"
    );
    if !confirmed(a, "pitupitu update")? {
        return Ok(json!({"what": "box", "updated": false}));
    }
    let mut done = update::apply_box(&c)
        .await
        .map_err(|e| anyhow::anyhow!("{e}"))?;
    if c.install == "brew" {
        say!(a, "upgraded pitupitu to {} with Homebrew", done.to);
    } else {
        say!(a, "installed pitupitu {} at {}", done.to, c.exe.display());
    }
    if a.no_restart {
        done.restart = "needed";
        say!(a, "restart `pitupitu connect` (or the service) to run it");
    } else if service::restart()? {
        say!(a, "box agent restarted; sessions untouched");
    } else {
        done.restart = "needed";
        say!(
            a,
            "no service installed; restart `pitupitu connect` yourself"
        );
    }
    Ok(serde_json::to_value(done)?)
}

async fn update_herdr(a: &UpdateArgs) -> Result<Value> {
    let cli = HerdrCli::new();
    let c = herdr_box::check(&cli)
        .await
        .map_err(|e| anyhow::anyhow!("{e}"))?;
    let current = c.status.version.clone();
    let newest = c.newest.clone().unwrap_or_else(|| "?".into());
    let newer = c.newer();
    if a.check {
        if newer {
            say!(a, "herdr {current} -> {newest}");
            say!(a, "run `pitupitu update herdr` to install it");
        } else {
            say!(a, "herdr {current} is the newest release");
        }
        if c.status.restart_needed {
            say!(
                a,
                "herdr's running server is older than the binary and waits for a restart"
            );
        }
        return Ok(
            json!({"current": current, "latest": c.newest, "update_available": newer,
            "install": c.install, "running": c.status.running,
            "restart_needed": c.status.restart_needed}),
        );
    }
    if !newer {
        say!(a, "herdr {current} is the newest release");
        return Ok(json!({"what": "herdr", "current": current, "nothing_to_update": true}));
    }
    say!(a, "herdr {current} -> {newest}");
    say!(
        a,
        "release notes: https://github.com/{}/releases",
        update::HERDR_REPO
    );
    if let Some(b) = &c.status.binary {
        say!(a, "binary: {}", b.display());
    }
    match c.install {
        "brew" => {
            say!(
                a,
                "installed with Homebrew: updated with `brew upgrade herdr`"
            )
        }
        "installer" => say!(a, "updated with herdr's own `herdr update`"),
        _ => bail!(
            "herdr at {} was installed some other way (mise, Nix, a build of your own); \
             update it that way",
            c.status
                .binary
                .as_deref()
                .map_or("an unknown path".into(), |b| b.display().to_string())
        ),
    }
    running_in_herdr(a).await;
    say!(
        a,
        "they keep running: the running herdr stays as it is and runs the new version once \
         you quit herdr and open it again"
    );
    if !confirmed(a, "pitupitu update herdr")? {
        return Ok(json!({"what": "herdr", "updated": false}));
    }
    let done = herdr_box::apply(&cli, &c)
        .await
        .map_err(|e| anyhow::anyhow!("{e}"))?;
    say!(a, "updated herdr {} -> {}", done.from, done.to);
    if done.restart == "needed" {
        say!(
            a,
            "herdr's running server is still {}: it keeps working and runs {} once you quit \
             herdr and open it again",
            done.from,
            done.to
        );
    }
    Ok(serde_json::to_value(done)?)
}

async fn status(cfg: &Config) -> Result<()> {
    println!("config: {}", cfg.path.display());
    println!("cloud: {}", cfg.cloud_url);
    match &cfg.api_key {
        None => println!("account: not signed in (run `pitupitu setup`)"),
        Some(key) => match device::me(&cfg.cloud_url, key).await {
            Ok(me) => println!("{}", me.describe()),
            Err(e) => println!("account: {e}"),
        },
    }
    let home = cfg.home.clone().unwrap_or_else(config::default_home);
    let files = home::scan(&home);
    println!(
        "home: {} ({} pitupitu file{})",
        home.display(),
        files.len(),
        if files.len() == 1 { "" } else { "s" }
    );
    let cli = herdr_box::cli();
    let (herdr, newest_herdr, newer_box) = tokio::join!(
        herdr_box::status(&cli),
        update::herdr_newest(),
        update::newer()
    );
    match herdr {
        None => println!(
            "herdr: not installed: pitupitu runs your agents in herdr; install it with `{}` \
             (or `pitupitu setup`), then {}",
            herdr_box::INSTALL_COMMAND,
            herdr_box::OPEN_HINT
        ),
        Some(s) => {
            let info = herdr_box::HerdrInfo::new(&s, s.running, newest_herdr.as_deref());
            println!(
                "herdr: {}{}, installed with {}, server {}",
                info.version,
                info.protocol
                    .map(|p| format!(" (protocol {p})"))
                    .unwrap_or_default(),
                match info.install {
                    "brew" => "Homebrew",
                    "installer" => "herdr's installer",
                    _ => "something else",
                },
                if info.running {
                    "running".to_string()
                } else {
                    format!("not running: {}", herdr_box::OPEN_HINT)
                },
            );
            if let Some(v) = &info.latest {
                println!("  newer herdr release {v}: `pitupitu update herdr`");
            }
            if info.restart_needed {
                println!(
                    "  herdr's running server{} is older than the binary; it runs the new one once you quit herdr and open it again",
                    s.server_version
                        .as_deref()
                        .map(|v| format!(" ({v})"))
                        .unwrap_or_default()
                );
            }
        }
    }
    let agents = inventory::available().await;
    println!(
        "agents: {}",
        if agents.is_empty() {
            "none found on PATH".to_string()
        } else {
            agents
                .iter()
                .map(|a| format!("{} ({})", a.kind, a.version))
                .collect::<Vec<_>>()
                .join(", ")
        }
    );
    let recent = inventory::recent(&config::home_dir());
    println!("recent project folders: {}", recent.len());
    println!("service: {}", service::status());
    if cfg!(target_os = "macos") {
        match mac_folders::last(&cfg.path) {
            Some(found) if !found.is_empty() => {
                println!("folders: {}", mac_folders::summary(&found))
            }
            Some(_) => {}
            None => println!("folders: not asked yet (`pitupitu setup` asks)"),
        }
    }
    match newer_box {
        Some(v) => println!(
            "version: {} (newer release {v}: `pitupitu update`)",
            update::current()
        ),
        None => println!("version: {}", update::current()),
    }
    Ok(())
}

#[cfg(test)]
mod skill_drift;

#[cfg(test)]
mod tests {
    use super::yes;

    #[test]
    fn enter_gives_the_default_and_y_or_n_decide() {
        assert!(yes("", true));
        assert!(!yes("", false));
        assert!(yes("  ", true));
        assert!(yes("Y", false));
        assert!(yes("yes", false));
        assert!(!yes("n", true));
        assert!(!yes("No", true));
    }
}
