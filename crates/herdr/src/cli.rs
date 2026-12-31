use crate::{
    AgentHost, AgentInfo, AgentKind, AgentStatus, Created, Error, PaneId, Result, StartOpts, TabId,
    Workspace, WorkspaceId,
};
use async_trait::async_trait;
use serde_json::Value;
use std::path::{Path, PathBuf};
use std::process::Stdio;
use std::time::Duration;
use tokio::process::Command;
use tracing::{debug, warn};

/// How long the screen must hold still after `idle` before an agent counts
/// as ready for a prompt.
const SETTLE: Duration = Duration::from_millis(1500);
/// How long a new pane's screen must hold still before its shell counts as
/// started. A shell with an instant prompt (Powerlevel10k) draws one at
/// once and redraws it half a second later, when its startup files are
/// done; a command typed before then can be lost.
const SHELL_SETTLE: Duration = Duration::from_millis(800);
/// Longest wait for a new pane's shell before `agent start` is tried
/// anyway (herdr then says whether it is ready).
const SHELL_WAIT: Duration = Duration::from_secs(10);

/// Drives herdr by shelling out to its CLI.
///
/// How long a prompt may sit unsent before Enter is pressed again.
const UNSENT: Duration = Duration::from_secs(3);

/// What of a prompt is looked for on the screen to tell it is still in
/// the input box: its first line's first 24 characters, when that is
/// enough to recognise it.
fn prompt_head(text: &str) -> Option<String> {
    let first = text.lines().map(str::trim).find(|l| !l.is_empty())?;
    let head: String = first.chars().take(24).collect();
    (head.chars().count() >= 6).then_some(head)
}

/// The CLI only works from inside a herdr-managed pane or with the server's
/// socket reachable; it inherits that context from the environment.
#[derive(Debug, Clone)]
pub struct HerdrCli {
    pub(crate) bin: String,
    /// A named herdr session (`--session`) instead of the default one.
    pub(crate) session: Option<String>,
}

impl Default for HerdrCli {
    fn default() -> Self {
        Self::new()
    }
}

/// Names a herdr session other than the default one, for tests only:
/// they run against a throwaway server and never touch the person's.
pub const SESSION_ENV: &str = "PITUPITU_HERDR_SESSION";

impl HerdrCli {
    /// Uses `$HERDR_BIN` if set, else `herdr` from `PATH`, and herdr's
    /// default session unless `$PITUPITU_HERDR_SESSION` names another.
    pub fn new() -> Self {
        Self {
            bin: std::env::var("HERDR_BIN").unwrap_or_else(|_| "herdr".to_string()),
            session: std::env::var(SESSION_ENV).ok().filter(|s| !s.is_empty()),
        }
    }

    pub fn with_binary(bin: impl Into<String>) -> Self {
        Self {
            bin: bin.into(),
            session: None,
        }
    }

    /// Every command against the named session `name`.
    pub fn with_session(mut self, name: impl Into<String>) -> Self {
        self.session = Some(name.into());
        self
    }

    pub fn session(&self) -> Option<&str> {
        self.session.as_deref()
    }

    /// The command line before the subcommand: the binary and, for a
    /// named session, `--session <name>`.
    pub(crate) fn command(&self) -> Command {
        let mut cmd = Command::new(&self.bin);
        if let Some(s) = &self.session {
            cmd.args(["--session", s]);
        }
        cmd
    }

    /// `herdr --version`, e.g. `herdr 0.9.3`.
    pub async fn version(&self) -> Result<String> {
        let (status, stdout, stderr) = self.exec(&["--version"]).await?;
        if !status.success() {
            return Err(Error::Exit {
                status: status.code().unwrap_or(-1),
                stderr: stderr.trim().to_string(),
            });
        }
        Ok(stdout.trim().to_string())
    }

    /// Run a command whose success output is `{"id":…,"result":{…}}` and
    /// return the `result` object. Errors come back as `{"error":{…}}` on
    /// stderr with exit status 1.
    async fn run_json(&self, args: &[&str]) -> Result<Value> {
        let (status, stdout, stderr) = self.exec(args).await?;
        if let Some(err) = parse_api_error(&stderr).or_else(|| parse_api_error(&stdout)) {
            return Err(err);
        }
        if !status.success() {
            return Err(Error::Exit {
                status: status.code().unwrap_or(-1),
                stderr: stderr.trim().to_string(),
            });
        }
        let value: Value = serde_json::from_str(&stdout)
            .map_err(|e| Error::Shape(format!("{e}: {}", stdout.trim())))?;
        value
            .get("result")
            .cloned()
            .ok_or_else(|| Error::Shape(format!("no `result` in {}", stdout.trim())))
    }

    /// The agent's recent transcript, with its colours when asked (older
    /// herdrs know no `--format`, so the plain read never passes it).
    async fn read_as(&self, agent: &str, lines: u32, ansi: bool) -> Result<String> {
        let lines = lines.to_string();
        let read = |source: &'static str| {
            let mut args = vec![
                "agent", "read", agent, "--source", source, "--lines", &lines,
            ];
            if ansi {
                args.extend(["--format", "ansi"]);
            }
            args
        };
        match self.run_text(&read("recent-unwrapped")).await {
            Ok(recent) if !blank(&recent) => return Ok(recent),
            Ok(_) => {}
            // An agent on the alternate screen has its history read by
            // scrolling, which herdr does only while it is idle; blocked
            // at a dialog it never is.
            Err(e) if e.code() == Some("agent_not_idle") => {}
            Err(e) => return Err(e),
        }
        // Dialogs (Claude Code's question UI, approvals) live on a screen
        // that `recent` does not see; the rendered viewport does.
        self.run_text(&read("visible")).await
    }

    /// Run a command whose success output is plain text (`agent read`).
    async fn run_text(&self, args: &[&str]) -> Result<String> {
        let (status, stdout, stderr) = self.exec(args).await?;
        if let Some(err) = parse_api_error(&stderr) {
            return Err(err);
        }
        if !status.success() {
            return Err(Error::Exit {
                status: status.code().unwrap_or(-1),
                stderr: stderr.trim().to_string(),
            });
        }
        Ok(stdout)
    }

    pub(crate) async fn exec(
        &self,
        args: &[&str],
    ) -> Result<(std::process::ExitStatus, String, String)> {
        debug!(bin = %self.bin, ?args, "herdr");
        let mut tries = 0;
        let out = loop {
            let run = self
                .command()
                .args(args)
                .stdin(Stdio::null())
                .stdout(Stdio::piped())
                .stderr(Stdio::piped())
                .output()
                .await;
            match run {
                // The binary is open for writing somewhere for a moment: an
                // update replacing it, or another process forked while a
                // writer still held it (the fork keeps the handle until its
                // exec). Gone within milliseconds; try again.
                Err(e) if e.kind() == std::io::ErrorKind::ExecutableFileBusy && tries < 50 => {
                    tries += 1;
                    tokio::time::sleep(Duration::from_millis(20)).await;
                }
                Err(e) => return Err(Error::Spawn(e)),
                Ok(out) => break out,
            }
        };
        Ok((
            out.status,
            String::from_utf8_lossy(&out.stdout).into_owned(),
            String::from_utf8_lossy(&out.stderr).into_owned(),
        ))
    }

    /// Ready for input means more than herdr's `idle`: right after start
    /// (and after the trust dialog, when Claude Code reloads) the status
    /// flips to idle a moment before the agent reads keys, and a prompt
    /// typed then is lost. So the visible screen must also hold still for
    /// a while (`docs/sessions.md`), and show something: Kilo Code 7.11 on a
    /// slow machine is idle to herdr seconds before it draws anything.
    async fn settled(&self, agent: &str, deadline: std::time::Instant) -> Result<()> {
        let mut last = String::new();
        let mut since = std::time::Instant::now();
        loop {
            let screen = self
                .run_text(&[
                    "agent", "read", agent, "--source", "visible", "--lines", "40",
                ])
                .await?;
            if screen != last || blank(&screen) {
                last = screen;
                since = std::time::Instant::now();
            } else if since.elapsed() >= SETTLE {
                return Ok(());
            }
            if std::time::Instant::now() >= deadline {
                return Ok(());
            }
            tokio::time::sleep(Duration::from_millis(300)).await;
        }
    }

    /// A prompt typed while the agent was still getting ready can stay in
    /// its input box, its Enter lost (Hermes Agent 0.19, about one start in
    /// six, when herdr saw it ready early). When, for `wait` after the
    /// prompt, the agent has not changed state and its screen has not
    /// changed apart from digits (a clock), and the prompt's start is on its
    /// last lines, Enter is pressed once more. A screen that moves is an
    /// agent at work that herdr has not seen working (Hermes 0.23, whose
    /// Enter would then break into the turn): left alone. Otherwise, the
    /// usual case, it returns as soon as the agent changes state.
    pub(crate) async fn submit_if_left(&self, agent: &str, head: &str, seq: u64, wait: Duration) {
        let end = std::time::Instant::now() + wait;
        let mut first: Option<String> = None;
        let mut looks = 0;
        let screen = loop {
            tokio::time::sleep(wait / 6).await;
            let Ok(now) = self.agent(agent).await else {
                return;
            };
            if now.state_change_seq != seq || !now.agent_status.is_ready() {
                return;
            }
            let Ok(s) = self
                .run_text(&[
                    "agent", "read", agent, "--source", "visible", "--lines", "40",
                ])
                .await
            else {
                return;
            };
            let still: String = s.chars().filter(|c| !c.is_ascii_digit()).collect();
            match &first {
                None => first = Some(still),
                Some(f) if *f != still => return,
                Some(_) => {}
            }
            looks += 1;
            // Two looks at least, so a screen that moves is seen moving.
            if std::time::Instant::now() >= end && looks >= 2 {
                break s;
            }
        };
        let lines: Vec<&str> = screen.lines().filter(|l| !l.trim().is_empty()).collect();
        let last = &lines[lines.len().saturating_sub(6)..];
        if last.iter().any(|l| l.contains(head)) {
            tracing::info!(agent, "the prompt stayed in the input box; pressing Enter");
            let _ = self.send_keys(agent, &["enter"]).await;
        }
    }

    /// Wait until a new pane's shell has started: its screen shows
    /// something and has held still for [`SHELL_SETTLE`], or `deadline`
    /// passed. Agents are started in panes made a moment before, and
    /// herdr refuses (`agent_pane_busy`) or loses the command while the
    /// shell is still reading its startup files.
    async fn shell_started(&self, pane: &PaneId, deadline: std::time::Instant) {
        let mut last = String::new();
        let mut since = std::time::Instant::now();
        while std::time::Instant::now() < deadline {
            let Ok(screen) = self
                .run_text(&[
                    "pane", "read", &pane.0, "--source", "visible", "--lines", "40",
                ])
                .await
            else {
                return;
            };
            if screen != last || blank(&screen) {
                last = screen;
                since = std::time::Instant::now();
            } else if since.elapsed() >= SHELL_SETTLE {
                return;
            }
            tokio::time::sleep(Duration::from_millis(150)).await;
        }
    }

    /// The folder trust dialog, answered without changing how the agent
    /// asks for permission ([`crate::detect::trust_keys`]): Claude Code's
    /// "Yes, I trust this folder", Codex's "No, ask me to approve".
    async fn answer_trust_prompt(&self, agent: &str) -> Result<bool> {
        let screen = self.read(agent, 40).await?;
        if crate::detect::dialog(&screen) != Some(crate::detect::Dialog::Trust) {
            return Ok(false);
        }
        let Some(keys) = crate::detect::trust_keys(&screen) else {
            return Ok(false);
        };
        debug!(agent, ?keys, "answering trust prompt");
        self.send_keys(agent, &keys).await?;
        Ok(true)
    }

    /// The same for a start herdr gave up on, when the agent has no name
    /// yet: answered in its pane, then named. `false`, with nothing
    /// pressed, when the pane shows no trust dialog.
    async fn answer_trust_in_pane(&self, name: &str, pane: &PaneId) -> Result<bool> {
        let screen = self
            .run_text(&[
                "pane", "read", &pane.0, "--source", "visible", "--lines", "40",
            ])
            .await?;
        if crate::detect::dialog(&screen) != Some(crate::detect::Dialog::Trust) {
            return Ok(false);
        }
        let Some(keys) = crate::detect::trust_keys(&screen) else {
            return Ok(false);
        };
        debug!(agent = name, ?keys, "answering trust prompt in the pane");
        let mut args = vec!["pane", "send-keys", &pane.0];
        args.extend_from_slice(&keys);
        // Unlike `agent send-keys`, it answers nothing.
        self.run_text(&args).await?;
        self.run_json(&["agent", "rename", &pane.0, name]).await?;
        Ok(true)
    }
}

/// Whether a transcript shows nothing, its SGR codes aside.
fn blank(text: &str) -> bool {
    let mut in_code = false;
    for ch in text.chars() {
        match ch {
            '\x1b' => in_code = true,
            'm' if in_code => in_code = false,
            _ if in_code => {}
            c if !c.is_whitespace() => return false,
            _ => {}
        }
    }
    true
}

/// The `kinds: a|b|c` line `herdr agent` prints with its command list
/// (on stderr, exit status 2: it is usage text, not a command).
fn parse_kinds(usage: &str) -> Vec<String> {
    usage
        .lines()
        .find_map(|l| l.trim().strip_prefix("kinds:"))
        .map(|k| {
            k.split('|')
                .map(|s| s.trim().to_string())
                .filter(|s| !s.is_empty())
                .collect()
        })
        .unwrap_or_default()
}

fn parse_api_error(text: &str) -> Option<Error> {
    let value: Value = serde_json::from_str(text.trim()).ok()?;
    let err = value.get("error")?;
    Some(Error::Api {
        code: err
            .get("code")
            .and_then(Value::as_str)
            .unwrap_or("unknown")
            .to_string(),
        message: err
            .get("message")
            .and_then(Value::as_str)
            .unwrap_or("")
            .to_string(),
    })
}

fn agent_from(result: Value) -> Result<AgentInfo> {
    let agent = result
        .get("agent")
        .cloned()
        .ok_or_else(|| Error::Shape(format!("no `agent` in {result}")))?;
    serde_json::from_value(agent).map_err(|e| Error::Shape(format!("agent: {e}")))
}

/// `workspace_created` / `tab_created` both carry `tab` and `root_pane`.
fn created_from(result: &Value) -> Result<Created> {
    let get = |path: &[&str]| -> Result<String> {
        let mut v = result;
        for key in path {
            v = v
                .get(key)
                .ok_or_else(|| Error::Shape(format!("created: missing {}", path.join("."))))?;
        }
        v.as_str()
            .map(str::to_string)
            .ok_or_else(|| Error::Shape(format!("created: {} not a string", path.join("."))))
    };
    Ok(Created {
        workspace_id: WorkspaceId(get(&["root_pane", "workspace_id"])?),
        tab_id: TabId(get(&["tab", "tab_id"])?),
        root_pane: PaneId(get(&["root_pane", "pane_id"])?),
        cwd: get(&["root_pane", "cwd"])?.into(),
    })
}

/// The folder a new workspace or tab opens in, `~` expanded, or
/// `no_such_directory` when it is not a folder on this machine. herdr
/// itself would open the home folder instead, and the agent would work
/// in the wrong place.
pub(crate) fn existing_dir(cwd: &Path) -> Result<PathBuf> {
    let dir = match cwd.strip_prefix("~") {
        Ok(rest) => match std::env::var_os("HOME") {
            Some(home) => Path::new(&home).join(rest),
            None => cwd.to_path_buf(),
        },
        Err(_) => cwd.to_path_buf(),
    };
    if dir.is_dir() {
        Ok(dir)
    } else {
        Err(Error::Api {
            code: "no_such_directory".into(),
            message: format!(
                "that folder does not exist on this machine: {}",
                cwd.display()
            ),
        })
    }
}

fn ms(d: Duration) -> String {
    d.as_millis().to_string()
}

#[async_trait]
impl AgentHost for HerdrCli {
    async fn list_workspaces(&self) -> Result<Vec<Workspace>> {
        let result = self.run_json(&["workspace", "list"]).await?;
        let ws = result
            .get("workspaces")
            .cloned()
            .ok_or_else(|| Error::Shape("workspace_list: no `workspaces`".into()))?;
        serde_json::from_value(ws).map_err(|e| Error::Shape(format!("workspace_list: {e}")))
    }

    async fn create_workspace(&self, cwd: &Path, label: &str) -> Result<Created> {
        let cwd = existing_dir(cwd)?;
        let cwd = cwd.to_string_lossy();
        let result = self
            .run_json(&[
                "workspace",
                "create",
                "--cwd",
                &cwd,
                "--label",
                label,
                "--no-focus",
            ])
            .await?;
        created_from(&result)
    }

    async fn create_tab(
        &self,
        workspace: &WorkspaceId,
        cwd: Option<&Path>,
        label: &str,
    ) -> Result<Created> {
        let cwd = cwd
            .map(existing_dir)
            .transpose()?
            .map(|c| c.to_string_lossy().into_owned());
        let mut args = vec![
            "tab",
            "create",
            "--workspace",
            &workspace.0,
            "--label",
            label,
            "--no-focus",
        ];
        if let Some(c) = &cwd {
            args.extend(["--cwd", c]);
        }
        let result = self.run_json(&args).await?;
        created_from(&result)
    }

    async fn close_workspace(&self, workspace: &WorkspaceId) -> Result<()> {
        self.run_json(&["workspace", "close", &workspace.0])
            .await
            .map(drop)
    }

    async fn close_tab(&self, tab: &TabId) -> Result<()> {
        self.run_json(&["tab", "close", &tab.0]).await.map(drop)
    }

    async fn close_pane(&self, pane: &PaneId) -> Result<()> {
        self.run_json(&["pane", "close", &pane.0]).await.map(drop)
    }

    async fn pane_tab(&self, pane: &PaneId) -> Result<TabId> {
        let result = self.run_json(&["pane", "get", &pane.0]).await?;
        result["pane"]["tab_id"]
            .as_str()
            .map(|t| TabId(t.to_string()))
            .ok_or_else(|| Error::Shape(format!("pane_info: no `pane.tab_id` in {result}")))
    }

    async fn focus_pane(&self, pane: &PaneId) -> Result<()> {
        // `agent focus` lands on the pane itself, so typing goes to it in
        // a split tab too. It has no answer for a pane without an agent,
        // and herdr has no other way to focus a pane by its id: those get
        // the workspace and the tab, which also say when the pane is gone.
        if self.run_json(&["agent", "focus", &pane.0]).await.is_ok() {
            return Ok(());
        }
        let result = self.run_json(&["pane", "get", &pane.0]).await?;
        let field = |name: &str| {
            result["pane"][name]
                .as_str()
                .map(str::to_string)
                .ok_or_else(|| Error::Shape(format!("pane_info: no `pane.{name}` in {result}")))
        };
        let (workspace, tab) = (field("workspace_id")?, field("tab_id")?);
        self.run_json(&["workspace", "focus", &workspace]).await?;
        self.run_json(&["tab", "focus", &tab]).await.map(drop)
    }

    async fn start_agent(
        &self,
        name: &str,
        kind: AgentKind,
        pane: &PaneId,
        opts: StartOpts,
    ) -> Result<AgentInfo> {
        let timeout = opts.timeout.map(ms);
        let mut args = vec![
            "agent",
            "start",
            name,
            "--kind",
            kind.as_str(),
            "--pane",
            &pane.0,
        ];
        if let Some(t) = &timeout {
            args.extend(["--timeout", t]);
        }
        if !opts.agent_args.is_empty() {
            args.push("--");
            args.extend(opts.agent_args.iter().map(String::as_str));
        }
        let settle = opts.timeout.unwrap_or(Duration::from_secs(30));
        let shell_deadline = std::time::Instant::now() + SHELL_WAIT.min(settle);
        self.shell_started(pane, shell_deadline).await;
        let started = loop {
            match self.run_json(&args).await {
                Err(e)
                    if e.code() == Some("agent_pane_busy")
                        && std::time::Instant::now() < shell_deadline =>
                {
                    debug!(pane = %pane.0, "shell not ready yet; trying again");
                    tokio::time::sleep(Duration::from_millis(300)).await;
                }
                other => break other,
            }
        };
        match started {
            Ok(_) => {}
            Err(e) if e.code() == Some("agent_not_ready") => {
                // The name is registered; the agent is sitting on a dialog,
                // or on a first-run screen that Esc closes (an advert).
                let screen = self.read(name, 40).await.unwrap_or_default();
                let answered = if let Some(keys) = crate::detect::dismiss_keys(&screen) {
                    debug!(agent = name, "closing a first-run screen");
                    self.send_keys(name, &keys).await?;
                    true
                } else if opts.accept_trust_prompt {
                    self.answer_trust_prompt(name).await?
                } else {
                    false
                };
                if !answered {
                    let screen = self.read(name, 20).await.unwrap_or_default();
                    return Err(Error::NotReady {
                        name: name.to_string(),
                        why: format!("blocked during startup:\n{}", screen.trim()),
                    });
                }
            }
            // Cline's trust question reads as "working" to herdr, which then
            // gives up on the start without registering the name.
            Err(e) if e.code() == Some("timeout") && opts.accept_trust_prompt => {
                if !self.answer_trust_in_pane(name, pane).await? {
                    return Err(e);
                }
            }
            Err(e) => return Err(e),
        }
        let deadline = std::time::Instant::now() + settle;
        let mut info = self
            .wait(name, &[AgentStatus::Idle, AgentStatus::Done], settle)
            .await?;
        if !info.agent_status.is_ready() {
            let screen = self.read(name, 40).await.unwrap_or_default();
            if let Some(keys) = crate::detect::dismiss_keys(&screen) {
                debug!(agent = name, "closing a first-run screen");
                self.send_keys(name, &keys).await?;
                info = self
                    .wait(name, &[AgentStatus::Idle, AgentStatus::Done], settle)
                    .await?;
            }
        }
        if !info.agent_status.is_ready() {
            let screen = self.read(name, 20).await.unwrap_or_default();
            warn!(agent = name, status = %info.agent_status, "agent not ready after start");
            return Err(Error::NotReady {
                name: name.to_string(),
                why: format!("{}:\n{}", info.agent_status, screen.trim()),
            });
        }
        self.settled(name, deadline).await?;
        self.agent(name).await
    }

    /// The kinds this herdr knows, from `herdr agent`'s usage text. That
    /// is printed without a server, so whether one answers is the
    /// caller's to say.
    async fn kinds(&self) -> Vec<String> {
        match self.exec(&["agent"]).await {
            Ok((_, stdout, stderr)) => {
                let k = parse_kinds(&stderr);
                if k.is_empty() {
                    parse_kinds(&stdout)
                } else {
                    k
                }
            }
            Err(_) => Vec::new(),
        }
    }

    /// Idle is not permission (`docs/sessions.md`): the live screen is
    /// looked at first, and a dialog there refuses the prompt whatever
    /// herdr's state says. herdr adds its own check on its state.
    async fn prompt(&self, agent: &str, text: &str) -> Result<AgentInfo> {
        let screen = self
            .run_text(&[
                "agent", "read", agent, "--source", "visible", "--lines", "40",
            ])
            .await?;
        if let Some(d) = crate::detect::dialog(&screen) {
            return Err(Error::Api {
                code: "agent_blocked".into(),
                message: format!("{d:?} dialog on screen; read it and answer with send_keys"),
            });
        }
        let before = self.agent(agent).await.ok().map(|a| a.state_change_seq);
        let info = self
            .run_json(&["agent", "prompt", agent, text])
            .await
            .and_then(agent_from)?;
        if let (Some(seq), Some(head)) = (before, prompt_head(text)) {
            let cli = self.clone();
            let agent = agent.to_string();
            tokio::spawn(async move { cli.submit_if_left(&agent, &head, seq, UNSENT).await });
        }
        Ok(info)
    }

    async fn agent(&self, agent: &str) -> Result<AgentInfo> {
        self.run_json(&["agent", "get", agent])
            .await
            .and_then(agent_from)
    }

    async fn list_agents(&self) -> Result<Vec<AgentInfo>> {
        let result = self.run_json(&["agent", "list"]).await?;
        let agents = result
            .get("agents")
            .cloned()
            .ok_or_else(|| Error::Shape("agent_list: no `agents`".into()))?;
        serde_json::from_value(agents).map_err(|e| Error::Shape(format!("agent_list: {e}")))
    }

    async fn wait(
        &self,
        agent: &str,
        until: &[AgentStatus],
        timeout: Duration,
    ) -> Result<AgentInfo> {
        let timeout = ms(timeout);
        let mut args = vec!["agent", "wait", agent];
        for status in until {
            args.extend(["--until", status.as_str()]);
        }
        args.extend(["--timeout", &timeout]);
        self.run_json(&args).await.and_then(agent_from)
    }

    async fn read(&self, agent: &str, lines: u32) -> Result<String> {
        self.read_as(agent, lines, false).await
    }

    async fn read_colored(&self, agent: &str, lines: u32) -> Result<String> {
        self.read_as(agent, lines, true).await
    }

    async fn send_keys(&self, agent: &str, keys: &[&str]) -> Result<()> {
        let mut args = vec!["agent", "send-keys", agent];
        args.extend_from_slice(keys);
        self.run_json(&args).await.map(drop)
    }
}

#[cfg(test)]
mod kinds_tests {
    use super::parse_kinds;

    /// `agent get` and `agent list` carry the agent's own session; the box
    /// sends on its agent, kind and value, and nothing else herdr says of it.
    #[test]
    fn the_agent_session_is_read_and_sent_on() {
        let result = serde_json::json!({"agent": {
            "agent": "claude", "agent_status": "idle", "pane_id": "w1:p1", "workspace_id": "w1",
            "cwd": "/work", "agent_session": {"agent": "claude", "kind": "id",
            "source": "herdr:claude", "value": "0f0e-1d1c"}}});
        let info = super::agent_from(result).unwrap();
        let s = info.agent_session.as_ref().unwrap();
        assert_eq!((s.kind.as_str(), s.value.as_str()), ("id", "0f0e-1d1c"));
        let sent = serde_json::to_value(&info).unwrap();
        assert_eq!(
            sent["agent_session"],
            serde_json::json!({"agent": "claude", "kind": "id", "value": "0f0e-1d1c"})
        );
    }

    #[test]
    fn no_agent_session_is_left_out_of_what_is_sent() {
        let result = serde_json::json!({"agent": {
            "agent": "kiro", "agent_status": "idle", "pane_id": "w1:p1", "workspace_id": "w1",
            "cwd": "/work"}});
        let info = super::agent_from(result).unwrap();
        assert_eq!(info.agent_session, None);
        let sent = serde_json::to_value(&info).unwrap();
        assert!(sent.get("agent_session").is_none(), "{sent}");
    }

    #[test]
    fn the_kinds_line_is_read_from_the_usage_text() {
        let usage = "herdr agent commands:\n  herdr agent list\n  targets accept unique agent names\n  kinds: pi|claude|codex|agy\n";
        assert_eq!(parse_kinds(usage), ["pi", "claude", "codex", "agy"]);
        assert!(parse_kinds("no such line").is_empty());
    }
}

#[cfg(all(test, unix))]
mod tests {
    use super::*;

    #[test]
    fn a_transcript_of_codes_and_spaces_is_blank() {
        assert!(blank("\x1b[0m  \n\x1b[38;2;1;2;3m \x1b[m"));
        assert!(!blank("\x1b[31mok\x1b[m"));
        assert!(!blank("plain"));
    }

    /// A stand-in `herdr` that answers `agent read` by source: `recent`
    /// as given, `visible` with the dialog.
    #[cfg(unix)]
    fn fake_herdr(recent: &str) -> (HerdrCli, std::path::PathBuf) {
        use std::os::unix::fs::PermissionsExt;
        let dir = std::env::temp_dir().join(format!(
            "pitupitu-herdr-{}-{}",
            std::process::id(),
            recent.len()
        ));
        std::fs::create_dir_all(&dir).unwrap();
        let bin = dir.join("herdr");
        let script = format!(
            "#!/bin/sh\ncase \"$*\" in\n  *recent-unwrapped*) {recent} ;;\n  *visible*) printf 'Option one or option two?\\n> 1. Option one\\n  2. Option two\\n' ;;\nesac\n"
        );
        std::fs::write(&bin, script).unwrap();
        std::fs::set_permissions(&bin, std::fs::Permissions::from_mode(0o755)).unwrap();
        (HerdrCli::with_binary(bin.to_string_lossy()), dir)
    }

    /// herdr 0.9 refuses `recent` for a blocked agent on the alternate
    /// screen.
    #[cfg(unix)]
    #[tokio::test]
    async fn a_blocked_agent_on_the_alternate_screen_is_read_from_the_viewport() {
        let (cli, dir) = fake_herdr(
            r#"echo '{"error":{"code":"agent_not_idle","message":"cannot read 80 lines while x is blocked"},"id":"cli:agent:read"}' >&2; exit 1"#,
        );
        let text = cli.read("x", 80).await.unwrap();
        assert!(text.contains("2. Option two"), "{text}");
        std::fs::remove_dir_all(dir).unwrap();
    }

    /// A missing folder is refused before herdr runs (it would open the
    /// home folder instead); an existing one reaches herdr.
    #[cfg(unix)]
    #[tokio::test]
    async fn a_missing_folder_is_refused_before_herdr_runs() {
        let (cli, dir) = fake_herdr("exit 0");
        let missing = dir.join("no-such-folder");
        let e = cli.create_workspace(&missing, "x").await.unwrap_err();
        assert_eq!(e.code(), Some("no_such_directory"));
        assert!(
            e.to_string().contains("does not exist on this machine"),
            "{e}"
        );
        let w = WorkspaceId("w1".into());
        let e = cli.create_tab(&w, Some(&missing), "x").await.unwrap_err();
        assert_eq!(e.code(), Some("no_such_directory"));
        // The folder exists: herdr is asked (and the stand-in answers nothing).
        let e = cli.create_workspace(&dir, "x").await.unwrap_err();
        assert_ne!(e.code(), Some("no_such_directory"));
        std::fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn a_folder_under_home_is_expanded() {
        let Some(home) = std::env::var_os("HOME") else {
            return;
        };
        assert_eq!(existing_dir(Path::new("~")).unwrap(), Path::new(&home));
        assert_eq!(
            existing_dir(Path::new("/")).unwrap(),
            Path::new("/").to_path_buf()
        );
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn other_read_errors_still_come_back() {
        let (cli, dir) = fake_herdr(
            r#"echo '{"error":{"code":"agent_not_found","message":"agent target x not found"},"id":"cli:agent:read"}' >&2; exit 1"#,
        );
        let e = cli.read("x", 80).await.unwrap_err();
        assert_eq!(e.code(), Some("agent_not_found"));
        std::fs::remove_dir_all(dir).unwrap();
    }
}

#[cfg(all(test, unix))]
mod prompt_tests {
    use super::*;

    /// A stand-in `herdr` that logs its arguments and answers `agent read`
    /// with `screen`, `agent prompt` with an agent.
    fn fake_herdr(screen: &str) -> (std::path::PathBuf, std::path::PathBuf) {
        use std::os::unix::fs::PermissionsExt;
        use std::sync::atomic::{AtomicUsize, Ordering};
        // Tests run in parallel and macOS clocks tick in microseconds, so
        // the time alone gave two tests one folder; the counter keeps
        // them apart.
        static NEXT: AtomicUsize = AtomicUsize::new(0);
        let dir = std::env::temp_dir().join(format!(
            "pitupitu-herdr-test-{}-{}-{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos(),
            NEXT.fetch_add(1, Ordering::Relaxed)
        ));
        std::fs::create_dir_all(&dir).unwrap();
        let log = dir.join("log");
        let screen_file = dir.join("screen");
        std::fs::write(&screen_file, screen).unwrap();
        let bin = dir.join("herdr");
        std::fs::write(
            &bin,
            format!(
                "#!/bin/sh\necho \"$*\" >> '{}'\ncase \"$1 $2\" in\n\
                 'agent read') cat '{}';;\n\
                 'agent prompt'|'agent get') echo '{{\"id\":1,\"result\":{{\"agent\":{{\"agent\":\"claude\",\"name\":\"n\",\
                 \"agent_status\":\"idle\",\"pane_id\":\"w1:p1\",\"workspace_id\":\"w1\",\"cwd\":\"/tmp\",\
                 \"state_change_seq\":3}}}}}}';;\n\
                 esac\n",
                log.display(),
                screen_file.display()
            ),
        )
        .unwrap();
        std::fs::set_permissions(&bin, std::fs::Permissions::from_mode(0o755)).unwrap();
        (bin, log)
    }

    /// `fake_herdr` whose `agent start` times out, as with Cline 3.0.77 in
    /// a new folder; the pane shows `screen`.
    fn herdr_that_times_out(screen: &str) -> (String, std::path::PathBuf) {
        use std::os::unix::fs::PermissionsExt;
        let (bin, log) = fake_herdr(screen);
        let wrapper = bin.with_file_name("herdr-timeout");
        std::fs::write(
            &wrapper,
            format!(
                "#!/bin/sh\ncase \"$1 $2\" in\n\
                 'agent start') echo \"$*\" >> '{0}'; \
                 echo '{{\"error\":{{\"code\":\"timeout\",\"message\":\"timed out waiting for agent startup\"}},\"id\":\"1\"}}'; exit 1;;\n\
                 'pane read') cat '{1}';;\n\
                 'pane send-keys') echo \"$*\" >> '{0}';;\n\
                 'agent rename') echo \"$*\" >> '{0}'; echo '{{\"id\":1,\"result\":{{}}}}';;\n\
                 'agent wait') exec '{2}' agent get;;\n\
                 *) exec '{2}' \"$@\";;\nesac\n",
                log.display(),
                log.with_file_name("screen").display(),
                bin.display()
            ),
        )
        .unwrap();
        std::fs::set_permissions(&wrapper, std::fs::Permissions::from_mode(0o755)).unwrap();
        (wrapper.display().to_string(), log)
    }

    fn accepting(accept_trust_prompt: bool) -> StartOpts {
        StartOpts {
            accept_trust_prompt,
            timeout: Some(Duration::from_secs(3)),
            ..Default::default()
        }
    }

    #[tokio::test]
    async fn a_trust_question_herdr_gave_up_on_is_answered_in_the_pane() {
        let trust = "◆  Do you trust the files in this folder?\n│  ● Yes, I trust this folder\n│  ○ No, exit\n│  ↑/↓ to navigate • Enter: confirm\n└\n";
        let pane = PaneId("w1:p1".into());

        let (bin, log) = herdr_that_times_out(trust);
        let started = HerdrCli::with_binary(bin)
            .start_agent("n", "cline".parse().unwrap(), &pane, accepting(true))
            .await;
        let log = std::fs::read_to_string(&log).unwrap();
        assert!(started.is_ok(), "{started:?}\n{log}");
        assert!(log.contains("pane send-keys w1:p1 enter"), "{log}");
        assert!(log.contains("agent rename w1:p1 n"), "{log}");

        // Not told to accept it, or no trust question there: herdr's
        // error, and nothing pressed.
        for (screen, accept) in [(trust, false), ("still loading\n", true)] {
            let (bin, log) = herdr_that_times_out(screen);
            let e = HerdrCli::with_binary(bin)
                .start_agent("n", "cline".parse().unwrap(), &pane, accepting(accept))
                .await
                .unwrap_err();
            assert_eq!(e.code(), Some("timeout"), "{e}");
            let log = std::fs::read_to_string(&log).unwrap();
            assert!(!log.contains("send-keys"), "{log}");
        }
    }

    #[tokio::test]
    async fn a_screen_still_blank_has_not_settled() {
        let (bin, log) = fake_herdr("\n   \n");
        let cli = HerdrCli::with_binary(bin.display().to_string());
        let screen = log.with_file_name("screen");
        let drawn = tokio::spawn(async move {
            tokio::time::sleep(SETTLE + Duration::from_millis(700)).await;
            std::fs::write(screen, "Ask anything\n").unwrap();
        });
        let started = std::time::Instant::now();
        cli.settled("n", started + Duration::from_secs(20))
            .await
            .unwrap();
        assert!(drawn.is_finished(), "settled on a blank screen");
        assert!(started.elapsed() >= SETTLE * 2);
        // One that never draws is given up on at the deadline.
        let (bin, _log) = fake_herdr("");
        let cli = HerdrCli::with_binary(bin.display().to_string());
        let end = std::time::Instant::now() + Duration::from_secs(1);
        cli.settled("n", end).await.unwrap();
    }

    #[tokio::test]
    async fn a_dialog_on_screen_refuses_the_prompt_before_herdr_is_asked() {
        let (bin, log) =
            fake_herdr("⏺ Bash(rm -rf build)\n\n Do you want to proceed?\n ❯ 1. Yes\n   2. No\n");
        let cli = HerdrCli::with_binary(bin.display().to_string());
        let e = cli.prompt("n", "hello").await.unwrap_err();
        assert_eq!(e.code(), Some("agent_blocked"), "{e}");
        let log = std::fs::read_to_string(&log).unwrap();
        assert!(log.contains("agent read n --source visible"), "{log}");
        assert!(!log.contains("agent prompt"), "{log}");
    }

    #[tokio::test]
    async fn a_prompt_left_in_the_input_box_gets_its_enter() {
        // Still idle at the same state after the prompt, its words on the
        // last lines: Enter once.
        let (bin, log) = fake_herdr("\nppbench ❯ Reply with exactly the word OK\n");
        let cli = HerdrCli::with_binary(bin.display().to_string());
        let head = prompt_head("Reply with exactly the word OK").unwrap();
        cli.submit_if_left("n", &head, 3, Duration::from_millis(60))
            .await;
        let log = std::fs::read_to_string(&log).unwrap();
        assert!(log.contains("agent send-keys n enter"), "{log}");

        // The agent moved on (another state): nothing pressed.
        let (bin, log) = fake_herdr("\nppbench ❯ Reply with exactly the word OK\n");
        let cli = HerdrCli::with_binary(bin.display().to_string());
        cli.submit_if_left("n", &head, 2, Duration::from_millis(60))
            .await;
        let log = std::fs::read_to_string(&log).unwrap();
        assert!(!log.contains("send-keys"), "{log}");

        // Not on the screen: nothing pressed.
        let (bin, log) = fake_herdr("\nppbench ❯ \n");
        let cli = HerdrCli::with_binary(bin.display().to_string());
        cli.submit_if_left("n", &head, 3, Duration::from_millis(60))
            .await;
        let log = std::fs::read_to_string(&log).unwrap();
        assert!(!log.contains("send-keys"), "{log}");

        // Herdr says idle but the screen moves (a spinner): at work, left
        // alone.
        let (bin, log) = fake_herdr("\n❯ Reply with exactly the word OK\n── Working…\n");
        let screen = log.with_file_name("screen");
        let spin = format!(
            "#!/bin/sh\n[ \"$2\" = read ] || exec '{1}' \"$@\"\n\
             n=$(cat '{0}.n' 2>/dev/null || echo 0); echo $((n+1)) > '{0}.n'\n\
             if [ $((n % 2)) = 0 ]; then sed -i.bak 's/Working…/Working… ⠋/' '{0}'; \
             else sed -i.bak 's/ ⠋//' '{0}'; fi\nexec '{1}' \"$@\"\n",
            screen.display(),
            bin.display()
        );
        let wrapper = bin.with_file_name("herdr-spin");
        std::fs::write(&wrapper, spin).unwrap();
        {
            use std::os::unix::fs::PermissionsExt;
            std::fs::set_permissions(&wrapper, std::fs::Permissions::from_mode(0o755)).unwrap();
        }
        let cli = HerdrCli::with_binary(wrapper.display().to_string());
        cli.submit_if_left("n", &head, 3, Duration::from_millis(120))
            .await;
        let log = std::fs::read_to_string(&log).unwrap();
        assert!(!log.contains("send-keys"), "{log}");

        assert_eq!(prompt_head("\n  ok\n"), None);
        assert_eq!(
            prompt_head("\nWater the meadow and the fence, please").as_deref(),
            Some("Water the meadow and the")
        );
    }

    #[tokio::test]
    async fn a_clear_screen_lets_the_prompt_through() {
        let (bin, log) = fake_herdr("> \n? for shortcuts\n");
        let cli = HerdrCli::with_binary(bin.display().to_string());
        let info = cli.prompt("n", "hello").await.unwrap();
        assert_eq!(info.state_change_seq, 3);
        let log = std::fs::read_to_string(&log).unwrap();
        assert!(log.contains("agent prompt n hello"), "{log}");
    }
}
