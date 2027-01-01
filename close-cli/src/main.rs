//! Close-Code CLI

use clap::{FromArgMatches, Parser, Subcommand};

use close_cli::app_client;

use close_cli::i18n;

use std::sync::Arc;

mod tui;

mod eval;

mod style;

mod parity;

mod term_probe;

mod log_sink;

mod automation_cli;

mod eco;

mod completions;

mod doctor;

#[path = "cli/gui_parity.rs"]
mod gui_parity;

/// Close-Code command line interface
#[derive(Parser, Debug)]
#[command(
    name = "close",
    version,
    about = "Close-Code: microkernel AI agent platform"
)]
struct Cli {
    /// Disable colour in the output (same as NO_COLOR=1)
    #[arg(long, global = true)]
    no_color: bool,

    /// Omitted means "interactive": a bare `close` on a terminal opens the TUI,
    /// and a bare `close` with stdin redirected prints the usage error below.
    /// It must NOT be an error at parse time, or clap's message is lost and the
    /// caller cannot tell "no arguments" from "bad arguments".
    #[command(subcommand)]
    command: Option<Command>,
}

#[derive(Subcommand, Debug)]
enum Command {
    /// Open or focus the desktop app
    #[command(name = "app", alias = "gui")]
    App,

    /// Print runtime health and run a quick self-test
    #[command(name = "self-test")]
    SelfTest,

    /// Ask the agent a question (mock provider by default)
    #[command(name = "ask")]
    Ask {
        /// The task or question for the agent
        task: String,
        /// Max ReAct steps
        #[arg(long, default_value_t = 8)]
        steps: usize,
        /// Provider id to use (a `[[profiles]]` name or a `[[providers]]` id)
        #[arg(long, default_value = "auto")]
        provider: String,
        /// Print steps + provider usage, including prompt-cache counters.
        #[arg(long)]
        trace: bool,
        /// v1.0.117: force the API wire for this run (openai / anthropic / gemini).
        /// Needed because a relay's host reveals nothing about the upstream
        /// protocol, and M1's cache proof only exists on the native wire.
        #[arg(long)]
        wire: Option<String>,
        /// Override the profile's base URL for this run.
        #[arg(long)]
        base_url: Option<String>,
        /// Override the profile's model id for this run.
        #[arg(long)]
        model: Option<String>,
        /// Enable extended thinking / reasoning for this run.
        #[arg(long)]
        reasoning: bool,
        /// Per-request output token cap (overrides [model].max_tokens for this run).
        #[arg(long, value_name = "N")]
        max_tokens: Option<u32>,
        /// Continue an existing conversation (the id `close session list` shows).
        /// Its messages become the model's context and the new turn is appended,
        /// so the app's sidebar sees this exchange too.
        #[arg(long, alias = "session-id")]
        session: Option<String>,
        /// Emit newline-delimited JSON run events to stdout instead of the
        /// human answer (reference headless --json parity).
        #[arg(long)]
        json: bool,
        /// Validate the final answer against a JSON Schema (inline JSON or a
        /// .json file path). Prints the structured value; retries once.
        #[arg(long, value_name = "SCHEMA")]
        output_schema: Option<String>,
        /// Run as if close was started in DIR (also the sandbox workspace).
        #[arg(short = 'C', long = "cd", value_name = "DIR")]
        cd: Option<String>,
        /// One-off sandbox tier: read-only | workspace | danger.
        #[arg(long, value_name = "MODE")]
        sandbox: Option<String>,
        /// Select a saved [[profiles]] entry by name (same as --provider <name>).
        #[arg(long, value_name = "NAME")]
        profile: Option<String>,
        /// reference-compatible permission preset: read-only | workspace-write | danger-full-access.
        #[arg(long, value_name = "PRESET")]
        permission_mode: Option<String>,
        /// Approval behavior after the preset: ask | never.
        #[arg(long, value_name = "POLICY")]
        approval_policy: Option<String>,
        /// Allow an extra directory for this run (repeatable).
        #[arg(long = "add-dir", value_name = "DIR")]
        add_dirs: Vec<String>,
        /// v5.3.1: run this turn inside a user-visible git worktree with this
        /// name (created in the Close pool, or reused when it exists). The
        /// session's tools work inside that worktree; nothing is merged.
        #[arg(long, value_name = "NAME")]
        worktree: Option<String>,
    },

    /// List registered tools, or manage persisted self-evolve tools
    #[command(name = "tools")]
    Tools {
        #[command(subcommand)]
        action: Option<ToolsAction>,
        /// Print the full description instead of the first sentence
        #[arg(long)]
        all: bool,
        /// Show effective tool guard rules (allow/deny/ask + command prefixes)
        #[arg(long)]
        guard: bool,
        /// Machine-readable JSON (with --guard)
        #[arg(long)]
        json: bool,
    },

    /// Run the eval suite and print a JSON report (M6)
    #[command(name = "eval")]
    Eval {
        #[command(subcommand)]
        action: EvalAction,
    },

    /// Repair a failing test suite with a bounded loop (M5)
    #[command(name = "fix")]
    Fix {
        /// Project directory
        #[arg(long, default_value = ".")]
        dir: String,
        /// Command that decides pass/fail (e.g. "cargo test -q")
        #[arg(long)]
        test_cmd: String,
        /// The task, used in the repair prompt
        task: String,
        /// Max repair rounds (hard cap 3)
        #[arg(long, default_value_t = 3)]
        rounds: usize,
        /// Provider id to use (a `[[profiles]]` name or a `[[providers]]` id)
        #[arg(long, default_value = "auto")]
        provider: String,
    },

    /// Show or exercise the capability policy (M4)
    #[command(name = "sandbox")]
    Sandbox {
        #[command(subcommand)]
        action: SandboxAction,
    },

    /// Show services, plugins, profile and config HMR
    #[command(name = "services")]
    Services {
        /// Machine-readable JSON
        #[arg(long)]
        json: bool,
    },

    /// Inspect or reload profile / bundle / patch config
    #[command(name = "profile", hide = true)]
    Profile {
        #[command(subcommand)]
        action: ProfileAction,
    },

    /// Switch the sandbox + approval preset
    #[command(name = "permission")]
    Permission {
        #[command(subcommand)]
        action: PermissionAction,
    },

    /// Manage project trust for the permission-preset matrix
    #[command(name = "trust")]
    Trust {
        #[command(subcommand)]
        action: TrustAction,
    },

    /// Print the repository map and what it costs
    #[command(name = "map")]
    Map {
        /// Directory to scan
        #[arg(long, default_value = ".")]
        dir: String,
        /// Token budget for the rendered map
        #[arg(long, default_value_t = 2000)]
        budget: usize,
        /// Print the map text, not just the measurements
        #[arg(long)]
        print: bool,
        /// Machine-readable stats + map
        #[arg(long)]
        json: bool,
    },

    /// Demo self-evolution: generate, build, reuse
    #[command(name = "evolve")]
    Evolve,

    /// Discover and list configured + local model providers
    #[command(name = "providers")]
    Providers,

    /// Manage model profiles
    #[command(name = "models")]
    Models {
        #[command(subcommand)]
        action: ModelsAction,
    },

    /// Custom vendor presets (list / set / delete)
    #[command(name = "vendor", alias = "vendors")]
    Vendor {
        #[command(subcommand)]
        action: VendorAction,
    },

    /// Image-generation endpoint settings (show / set / test)
    #[command(name = "image")]
    Image {
        #[command(subcommand)]
        action: ImageAction,
    },

    /// Outbound network policy (status / recent egress)
    #[command(name = "net")]
    Net {
        #[command(subcommand)]
        action: NetAction,
    },

    /// Show the local token-usage ledger
    #[command(name = "usage")]
    Usage {
        /// Window for the per-day series, in days (totals stay all-time)
        #[arg(long, default_value_t = 30)]
        days: u32,
        /// Machine-readable JSON
        #[arg(long, default_value_t = false)]
        json: bool,
    },

    /// MCP: serve or list configured servers
    #[command(name = "mcp")]
    Mcp {
        #[command(subcommand)]
        action: McpAction,
    },

    /// Manage WASM plugins (~/.close-code/plugins/)
    #[command(name = "plugin")]
    Plugin {
        #[command(subcommand)]
        action: PluginAction,
    },

    /// Export a session as JSON or Markdown
    #[command(name = "export")]
    Export {
        /// Output format: json | md
        #[arg(long, default_value = "json")]
        format: String,
        /// Session id to export
        #[arg(long)]
        session: String,
    },

    /// Conversations: list, open, rename, pin, delete, truncate
    #[command(name = "session", alias = "sessions")]
    Session {
        #[command(subcommand)]
        action: SessionAction,
    },

    /// User-visible git worktrees of the Close pool
    #[command(name = "worktree")]
    Worktree {
        #[command(subcommand)]
        action: WorktreeAction,
    },

    /// Long-term memory: list / add / search / remove across scopes
    #[command(name = "memory")]
    Memory {
        #[command(subcommand)]
        action: MemoryAction,
    },

    /// The settings the app's Settings panel shows
    #[command(name = "settings")]
    Settings {
        #[command(subcommand)]
        action: Option<SettingsAction>,
        /// Machine-readable JSON (same as `settings show --json`)
        #[arg(long)]
        json: bool,
    },

    /// The plan / todo list a conversation is working through
    #[command(name = "plan")]
    Plan {
        /// Conversation id (default: the most recent one)
        #[arg(long)]
        session: Option<String>,
        /// Machine-readable JSON
        #[arg(long)]
        json: bool,
    },

    /// Background jobs (the app's Jobs panel)
    #[command(name = "jobs")]
    Jobs {
        /// Only this conversation
        #[arg(long)]
        session: Option<String>,
        /// Machine-readable JSON
        #[arg(long)]
        json: bool,
    },

    /// Undo the file changes a turn made
    #[command(name = "undo")]
    Undo {
        /// Task id; omit to list what can be undone
        task: Option<String>,
        /// Undo one file only
        #[arg(long)]
        path: Option<String>,
        /// Machine-readable JSON
        #[arg(long)]
        json: bool,
    },

    /// What the recent turns changed (the app's Changes panel)
    #[command(name = "changes")]
    Changes {
        /// How many turns back to look (default 50; `--recent 0` means all)
        #[arg(long, default_value_t = 50)]
        recent: usize,
        /// Machine-readable JSON
        #[arg(long)]
        json: bool,
    },

    /// Browse the workspace the app's Files panel shows
    #[command(name = "files")]
    Files {
        #[command(subcommand)]
        action: FilesAction,
    },

    /// Attach to the running app instead of its DB
    #[command(name = "attach")]
    Attach {
        /// List the sessions running in that runtime
        #[arg(long)]
        ps: bool,
        /// Machine-readable JSON
        #[arg(long)]
        json: bool,
    },

    /// Configure or consult the second model
    #[command(name = "advisor")]
    Advisor {
        #[command(subcommand)]
        action: AdvisorAction,
    },

    /// v1.1.22: third-party skill packs (SKILL.md)
    #[command(name = "skill", alias = "skills")]
    Skill {
        #[command(subcommand)]
        action: SkillAction,
    },

    /// v1.1.22: tasks running in other conversations (the shared ledger)
    #[command(name = "tasks")]
    Tasks {
        /// Task id (or unique prefix); omit to list
        id: Option<String>,
        /// Include finished tasks
        #[arg(long)]
        all: bool,
    },

    /// Safety rules the user has permanently allowed
    #[command(name = "allowlist")]
    Allowlist {
        #[command(subcommand)]
        action: Option<AllowlistAction>,
    },

    /// Auto-update: check or install a staged build
    #[command(name = "update")]
    Update {
        #[command(subcommand)]
        action: UpdateAction,
    },

    /// Atelier (local autonomy): contracts, checks, repair, local ledger
    #[command(name = "super", alias = "super-agent", alias = "atelier")]
    Super {
        /// Goal for the Atelier mission
        goal: String,
        /// Skip the independent verification pass
        #[arg(long)]
        no_verify: bool,
        /// Print the mission record as JSON
        #[arg(long)]
        json: bool,
        /// Maximum repair contracts per contract (default 1)
        #[arg(long, default_value_t = 1)]
        rework: u32,
        /// Resume the newest active mission for this goal (same as re-running the goal)
        #[arg(long)]
        resume: bool,
        /// Maximum Artisan contracts running concurrently (default 1: sequential)
        #[arg(long, default_value_t = 1)]
        max_parallel: usize,
        /// Per-contract token slice; a contract that spends it is blocked with a concrete reason
        #[arg(long, default_value_t = 0)]
        slice_tokens: u64,
        /// Highest risk tier approved without --yes (L0..L4; default L4 = no gate)
        #[arg(long)]
        approve_risk: Option<String>,
        /// Approve every risk tier (L4) non-interactively
        #[arg(long)]
        yes: bool,
        /// Force local/offline provider profiles only (never cloud); errors when none is configured
        #[arg(long)]
        offline: bool,
        /// Provider profile id for Planner/Artisan/Clerk roles
        #[arg(long)]
        provider: Option<String>,
        /// Provider profile id for the Inspector role (a different profile makes it model-independent)
        #[arg(long)]
        inspector_provider: Option<String>,
        /// Record a pause on the mission ledger and exit without forging
        #[arg(long)]
        pause: bool,
        /// Stop the mission: release live leases, record MissionStopped and exit
        #[arg(long)]
        stop: bool,
    },

    /// Atelier missions: new, list, show, dag, deliverables, approve, pause/resume/stop, promotions
    #[command(name = "mission", alias = "missions")]
    Mission {
        #[command(subcommand)]
        action: MissionAction,
    },

    /// Legacy Close items (compatibility; use Atelier super/mission)
    #[command(name = "item")]
    Item {
        #[command(subcommand)]
        action: ItemAction,
    },

    /// Legacy Close conversation (compatibility; use Atelier)
    #[command(name = "close")]
    Close {
        /// Goal to send into the legacy Close conversation (omit to open it)
        goal: Option<String>,
        /// Create a fresh legacy Close conversation instead of reusing the latest one
        #[arg(long)]
        new: bool,
        /// Print the item, tasks and brief instead of sending a goal
        #[arg(long)]
        status: bool,
        /// Wait for the turn to finish and print the final answer
        #[arg(long)]
        wait: bool,
        #[arg(long)]
        json: bool,
    },

    /// Create, list, edit and run scheduled tasks
    #[command(name = "schedule")]
    Schedule {
        #[command(subcommand)]
        action: ScheduleAction,
    },

    /// Durable per-session goals and the sequential round driver
    #[command(name = "goal")]
    Goal {
        #[command(subcommand)]
        action: GoalAction,
    },

    /// Shared agent-team task board (DAG, claim, complete, reassign)
    #[command(name = "team")]
    Team {
        #[command(subcommand)]
        action: TeamAction,
    },

    /// Workflow definitions, runs, and the Ralph fresh-agent loop
    #[command(name = "workflow")]
    Workflow {
        #[command(subcommand)]
        action: WorkflowAction,
    },

    /// Webhook rules, local trigger/test, and durable notifications
    #[command(name = "webhook")]
    Webhook {
        #[command(subcommand)]
        action: WebhookCliAction,
    },

    /// Automation: schedules, goals, team tasks, workflows, webhooks
    #[command(name = "automation")]
    Automation {
        #[command(subcommand)]
        action: Option<AutomationAction>,
        /// Machine-readable JSON overview
        #[arg(long)]
        json: bool,
    },
    /// v3.2: Office documents — convert, render preview, recalculate
    #[command(name = "office", hide = true)]
    Office {
        #[command(subcommand)]
        action: OfficeAction,
    },

    /// v3.2: hooks — list native and settings-json / hooks-json compatible hooks
    #[command(name = "hooks", hide = true)]
    Hooks {
        #[command(subcommand)]
        action: HooksAction,
    },

    /// v3.2: IM channels — list and send a message
    #[command(name = "im", hide = true)]
    Im {
        #[command(subcommand)]
        action: ImAction,
    },

    /// v3.2: sub-agent provider catalog (spawn, fork, stream-json, app-server, acp, agent-sdk)
    #[command(name = "subagents", hide = true)]
    Subagents {
        /// Machine-readable JSON
        #[arg(long)]
        json: bool,
    },

    /// Long-lived app-server daemon (queue, replay, health, auth)
    #[command(name = "serve")]
    Serve {
        /// Bind address (default loopback only)
        #[arg(long, default_value = "127.0.0.1")]
        host: String,
        /// Listen port (0 = OS picks a free port)
        #[arg(long, default_value_t = 8788)]
        port: u16,
        /// File containing the daemon token (else CLOSE_SERVE_TOKEN or generated)
        #[arg(long, value_name = "PATH")]
        token_file: Option<std::path::PathBuf>,
        /// State directory for serve.db / serve.json (default <data>/serve)
        #[arg(long, value_name = "DIR")]
        state_dir: Option<std::path::PathBuf>,
        /// Default working directory for sessions
        #[arg(short = 'C', long = "cd", alias = "cwd", value_name = "DIR")]
        cwd: Option<std::path::PathBuf>,
        /// Provider id for turns (auto | mock | a profile/provider id)
        #[arg(long, default_value = "auto")]
        provider: String,
        /// Model override for turns
        #[arg(long)]
        model: Option<String>,
        /// Wire override for turns (openai/anthropic/gemini/gateway)
        #[arg(long)]
        wire: Option<String>,
        /// Base URL override for turns
        #[arg(long)]
        base_url: Option<String>,
        /// One-off sandbox tier: read-only | workspace | danger
        #[arg(long)]
        sandbox: Option<String>,
    },

    /// Serve SDK clients over stdio JSON-RPC
    #[command(name = "sdk")]
    Sdk,

    /// Serve Agent Client Protocol clients over stdio
    #[command(name = "acp")]
    Acp {
        /// Provider id for turns (auto | mock | a profile/provider id)
        #[arg(long, default_value = "auto")]
        provider: String,
        /// Model override for turns
        #[arg(long)]
        model: Option<String>,
        /// Default working directory advertised/used by sessions
        #[arg(long)]
        cwd: Option<String>,
    },

    /// Serve the browser Web UI on the shared desktop backend
    #[command(name = "web")]
    Web {
        /// Bind address: one concrete local IP literal (wildcards rejected)
        #[arg(long, default_value = "127.0.0.1")]
        host: String,
        /// Listen port (0 = OS picks a free port)
        #[arg(long, default_value_t = 8787)]
        port: u16,
        /// Do not open the default browser
        #[arg(long)]
        no_open: bool,
        /// Advertise this HTTP(S) root in the printed URL (grants no trust)
        #[arg(long)]
        public_url: Option<String>,
        /// Extra authority the /api host fence accepts (host or host:port; repeatable)
        #[arg(long = "trusted-host")]
        trusted_hosts: Vec<String>,
        /// PEM server certificate chain (requires --tls-key)
        #[arg(long)]
        tls_cert: Option<std::path::PathBuf>,
        /// Unencrypted PEM private key (requires --tls-cert)
        #[arg(long)]
        tls_key: Option<std::path::PathBuf>,
    },

    /// Manage generic provider credentials (keychain API keys)
    #[command(name = "auth")]
    Auth {
        #[command(subcommand)]
        action: AuthAction,
    },

    /// View, export, import, enable or reset the display language dictionary
    #[command(name = "lang")]
    Lang {
        #[command(subcommand)]
        action: Option<LangAction>,
    },

    /// Check the CLI / app launcher wiring and print next steps
    #[command(name = "doctor")]
    Doctor {
        /// Machine-readable JSON
        #[arg(long)]
        json: bool,
    },

    /// Print a shell completion script (bash | zsh | fish)
    #[command(name = "completions")]
    Completions {
        /// Shell name: bash | zsh | fish
        shell: String,
    },
}

/// v5.3.1: user-replaceable language dictionary (schema v1, see docs/i18n.md).
#[derive(Subcommand, Debug)]
enum LangAction {
    /// Show the current dictionary and installed dictionaries (default)
    Status,
    /// List dictionaries installed in the user folder
    List,
    /// Print the built-in English dictionary JSON, or write it to FILE
    Export {
        /// Destination file (omit to print to stdout)
        #[arg(value_name = "FILE")]
        file: Option<String>,
    },
    /// Install a dictionary JSON file (enabled unless --no-activate)
    Import {
        /// Dictionary JSON file using schema v1
        #[arg(value_name = "FILE")]
        file: String,
        /// Dictionary name (default: the file stem)
        #[arg(long)]
        name: Option<String>,
        /// Store the dictionary without enabling it
        #[arg(long)]
        no_activate: bool,
    },
    /// Enable an installed dictionary by name, or import and enable a file
    Use {
        /// Installed dictionary name or path to a dictionary JSON file
        #[arg(value_name = "NAME|FILE")]
        spec: String,
    },
    /// Return to the built-in English dictionary
    Reset,
}

#[derive(Subcommand, Debug)]
enum AuthAction {
    /// Show credential store kind and which provider env variables are set
    /// (never prints a secret)
    Status {
        /// Machine-readable JSON
        #[arg(long)]
        json: bool,
    },
    /// Move plaintext keys in config.toml into the OS keychain
    Migrate {
        /// Machine-readable JSON
        #[arg(long)]
        json: bool,
    },
    /// Retry reading every keychain reference (after unlocking the keychain)
    Retry {
        /// Machine-readable JSON
        #[arg(long)]
        json: bool,
    },
    /// Store an API key in the credential store and print its keyring: reference
    Set {
        /// Keychain entry id
        name: String,
        /// Read the key from stdin (one line)
        #[arg(long)]
        value_stdin: bool,
        /// Read the key from a private file
        #[arg(long, value_name = "PATH")]
        value_file: Option<std::path::PathBuf>,
    },
}

#[derive(Subcommand, Debug)]
enum ScheduleAction {
    /// List scheduled tasks (active first)
    List {
        #[arg(long)]
        active: bool,
        #[arg(long)]
        inactive: bool,
        #[arg(long, default_value_t = 50)]
        limit: usize,
        #[arg(long, default_value_t = 0)]
        offset: usize,
        #[arg(long)]
        json: bool,
    },
    /// View one scheduled task
    View {
        id: String,
        #[arg(long)]
        json: bool,
    },
    /// Create a scheduled task
    Create {
        #[arg(long)]
        title: String,
        #[arg(long)]
        prompt: String,
        #[arg(long)]
        rrule: Option<String>,
        #[arg(long)]
        after: Option<u64>,
        #[arg(long)]
        every: Option<u64>,
        #[arg(long)]
        at: Option<String>,
        #[arg(long)]
        daily: Option<String>,
        #[arg(long)]
        weekly: Option<String>,
        #[arg(long)]
        weekdays: Option<String>,
        #[arg(long)]
        cron: Option<String>,
        #[arg(long)]
        timezone: Option<String>,
        #[arg(long, default_value = "this_session")]
        target: String,
        #[arg(long)]
        session: Option<String>,
        #[arg(long)]
        json: bool,
    },
    /// Update, pause, resume or retime a scheduled task
    Edit {
        id: String,
        #[arg(long)]
        title: Option<String>,
        #[arg(long)]
        prompt: Option<String>,
        #[arg(long)]
        rrule: Option<String>,
        #[arg(long)]
        after: Option<u64>,
        #[arg(long)]
        every: Option<u64>,
        #[arg(long)]
        at: Option<String>,
        #[arg(long)]
        daily: Option<String>,
        #[arg(long)]
        weekly: Option<String>,
        #[arg(long)]
        weekdays: Option<String>,
        #[arg(long)]
        cron: Option<String>,
        #[arg(long)]
        timezone: Option<String>,
        #[arg(long)]
        target: Option<String>,
        #[arg(long)]
        pause: bool,
        #[arg(long)]
        resume: bool,
        #[arg(long)]
        expected_updated_at: Option<String>,
        #[arg(long)]
        session: Option<String>,
        #[arg(long)]
        json: bool,
    },
    /// Delete a scheduled task
    Delete {
        id: String,
        #[arg(long)]
        expected_updated_at: Option<String>,
        #[arg(long)]
        json: bool,
    },
    /// Deliver a task now
    Run {
        id: String,
        #[arg(long)]
        json: bool,
    },
    /// Deliver every due task once
    Tick {
        #[arg(long)]
        json: bool,
    },
    /// Show delivery history for a task
    History {
        id: String,
        #[arg(long)]
        json: bool,
    },
}

#[derive(Subcommand, Debug)]
enum GoalAction {
    /// Show the session goal
    Show {
        #[arg(long)]
        session: Option<String>,
        #[arg(long)]
        json: bool,
    },
    /// Create a goal (and arm it)
    Create {
        objective: String,
        #[arg(long)]
        max_rounds: Option<u32>,
        #[arg(long)]
        session: Option<String>,
        #[arg(long)]
        json: bool,
    },
    /// Edit the objective and/or round cap
    Edit {
        objective: Option<String>,
        #[arg(long)]
        max_rounds: Option<u32>,
        #[arg(long)]
        session: Option<String>,
        #[arg(long)]
        json: bool,
    },
    /// Pause the active goal
    Pause {
        #[arg(long)]
        session: Option<String>,
        #[arg(long)]
        json: bool,
    },
    /// Resume a paused/blocked/disarmed goal
    Resume {
        #[arg(long)]
        session: Option<String>,
        #[arg(long)]
        json: bool,
    },
    /// Mark the goal complete
    Complete {
        #[arg(long)]
        session: Option<String>,
        #[arg(long)]
        json: bool,
    },
    /// Mark the goal blocked with a reason
    Block {
        #[arg(long, default_value = "cli-reported")]
        code: String,
        #[arg(long, default_value = "blocked from CLI")]
        message: String,
        #[arg(long)]
        session: Option<String>,
        #[arg(long)]
        json: bool,
    },
    /// Clear the current goal
    Clear {
        #[arg(long)]
        session: Option<String>,
        #[arg(long)]
        json: bool,
    },
    /// Drive admitted goal rounds in the foreground
    Drive {
        #[arg(long)]
        session: Option<String>,
        #[arg(long)]
        rounds: Option<u32>,
        #[arg(long, default_value = "auto")]
        provider: String,
        #[arg(long)]
        json: bool,
    },
}

#[derive(Subcommand, Debug)]
enum OfficeAction {
    /// Convert a document; the input is never modified
    Convert {
        input: String,
        /// Target format (pdf, docx, odt, txt, md, html, xlsx, ods, csv, json, pptx, odp)
        #[arg(long)]
        format: String,
        /// Explicit output path (default: beside the input as <stem>-converted.<format>)
        #[arg(long)]
        output: Option<String>,
    },
    /// Render preview pages of an office file or PDF
    Render {
        input: String,
        /// One-based pages (repeatable)
        #[arg(long = "page")]
        pages: Vec<usize>,
        /// Worksheet name for spreadsheet inputs
        #[arg(long)]
        sheet: Option<String>,
        /// A1 range (requires --sheet)
        #[arg(long)]
        range: Option<String>,
        #[arg(long)]
        dpi: Option<u32>,
        #[arg(long)]
        renderer: Option<String>,
        #[arg(long)]
        json: bool,
    },
    /// Recalculate a workbook and save as xlsx or ods
    Recalculate {
        input: String,
        #[arg(long)]
        format: String,
        #[arg(long)]
        output: Option<String>,
    },
}

#[derive(Subcommand, Debug)]
enum HooksAction {
    /// List the hooks the engine loads for a workspace (default: current directory)
    List {
        #[arg(long, default_value = ".")]
        dir: String,
    },
}

#[derive(Subcommand, Debug)]
enum TeamAction {
    /// Enable the shared board for a root conversation
    Enable {
        #[arg(long)]
        root: Option<String>,
        #[arg(long)]
        json: bool,
    },
    /// Disable the shared board
    Disable {
        #[arg(long)]
        root: Option<String>,
        #[arg(long)]
        json: bool,
    },
    /// List shared tasks
    List {
        #[arg(long)]
        root: Option<String>,
        #[arg(long)]
        status: Option<String>,
        #[arg(long)]
        owner: Option<String>,
        #[arg(long)]
        ready: Option<bool>,
        #[arg(long)]
        json: bool,
    },
    /// Create a shared task
    Create {
        #[arg(long)]
        subject: String,
        #[arg(long)]
        description: String,
        #[arg(long, value_delimiter = ',')]
        blocked_by: Vec<String>,
        #[arg(long = "write-scope", value_delimiter = ',')]
        write_scopes: Vec<String>,
        #[arg(long)]
        root: Option<String>,
        #[arg(long)]
        json: bool,
    },
    /// Show one shared task
    Show {
        id: String,
        #[arg(long)]
        root: Option<String>,
        #[arg(long)]
        json: bool,
    },
    /// Apply any compare-and-set task action
    Update {
        id: String,
        #[arg(long)]
        expected_revision: u64,
        #[arg(long)]
        action: String,
        #[arg(long)]
        subject: Option<String>,
        #[arg(long)]
        description: Option<String>,
        #[arg(long, value_delimiter = ',')]
        blocked_by: Option<Vec<String>>,
        #[arg(long = "write-scope", value_delimiter = ',')]
        write_scopes: Option<Vec<String>>,
        #[arg(long)]
        owner: Option<String>,
        #[arg(long, default_value = "root")]
        caller: String,
        #[arg(long)]
        root: Option<String>,
        #[arg(long)]
        json: bool,
    },
    /// Claim a ready pending task
    Claim {
        id: String,
        #[arg(long)]
        expected_revision: u64,
        #[arg(long, default_value = "root")]
        caller: String,
        #[arg(long)]
        root: Option<String>,
        #[arg(long)]
        json: bool,
    },
    /// Complete an in-progress task
    Complete {
        id: String,
        #[arg(long)]
        expected_revision: u64,
        #[arg(long, default_value = "root")]
        caller: String,
        #[arg(long)]
        root: Option<String>,
        #[arg(long)]
        json: bool,
    },
    /// Release an in-progress task
    Release {
        id: String,
        #[arg(long)]
        expected_revision: u64,
        #[arg(long, default_value = "root")]
        caller: String,
        #[arg(long)]
        root: Option<String>,
        #[arg(long)]
        json: bool,
    },
    /// Reopen a completed task
    Reopen {
        id: String,
        #[arg(long)]
        expected_revision: u64,
        #[arg(long, default_value = "root")]
        caller: String,
        #[arg(long)]
        root: Option<String>,
        #[arg(long)]
        json: bool,
    },
    /// Delete a task (refused while it still blocks dependents)
    Delete {
        id: String,
        #[arg(long)]
        expected_revision: u64,
        #[arg(long, default_value = "root")]
        caller: String,
        #[arg(long)]
        root: Option<String>,
        #[arg(long)]
        json: bool,
    },
}

#[derive(Subcommand, Debug)]
enum WorkflowAction {
    /// List definitions and recent runs
    List {
        #[arg(long)]
        json: bool,
    },
    /// Show one definition
    Show {
        name: String,
        #[arg(long)]
        json: bool,
    },
    /// Save a definition from a JSON file
    Save {
        file: String,
        #[arg(long)]
        json: bool,
    },
    /// Delete a user definition
    Delete {
        name: String,
        #[arg(long)]
        json: bool,
    },
    /// Run a definition in the foreground
    Run {
        name: String,
        #[arg(long, default_value = "{}")]
        args: String,
        #[arg(long)]
        session: Option<String>,
        #[arg(long)]
        json: bool,
    },
    /// List runs, or show one run by id
    Runs {
        id: Option<String>,
        #[arg(long)]
        json: bool,
    },
    /// Run the Ralph fresh-agent loop
    Ralph {
        objective: String,
        #[arg(long)]
        max_rounds: Option<u32>,
        #[arg(long)]
        session: Option<String>,
        #[arg(long, default_value = "auto")]
        provider: String,
        #[arg(long)]
        json: bool,
    },
}

#[derive(Subcommand, Debug)]
enum WebhookCliAction {
    /// List rules and recent notifications
    List {
        #[arg(long)]
        json: bool,
    },
    /// Create a rule
    Create {
        #[arg(long)]
        name: String,
        #[arg(long)]
        secret: Option<String>,
        #[arg(long)]
        event_filter: Option<String>,
        #[arg(long, default_value = "notify")]
        action: String,
        #[arg(long)]
        title: Option<String>,
        #[arg(long)]
        prompt: Option<String>,
        #[arg(long)]
        session: Option<String>,
        #[arg(long)]
        workflow: Option<String>,
        #[arg(long)]
        objective: Option<String>,
        #[arg(long)]
        max_rounds: Option<u32>,
        #[arg(long)]
        message: Option<String>,
        #[arg(long)]
        json: bool,
    },
    /// Update a rule (enable/disable, name, secret, event filter)
    Edit {
        id: String,
        #[arg(long)]
        name: Option<String>,
        #[arg(long)]
        secret: Option<String>,
        #[arg(long)]
        clear_secret: bool,
        #[arg(long)]
        event_filter: Option<String>,
        #[arg(long)]
        clear_event: bool,
        #[arg(long)]
        enable: bool,
        #[arg(long)]
        disable: bool,
        #[arg(long)]
        json: bool,
    },
    /// Delete a rule
    Delete {
        id: String,
        #[arg(long)]
        json: bool,
    },
    /// Deliver a synthetic test payload. With a positional rule id it runs the
    /// automation rule engine; with --id (or neither) it delivers an event to
    /// the outbound endpoints configured in webhooks.json.
    Test {
        /// Rule id (automation rule engine)
        id: Option<String>,
        /// Outbound endpoint id from webhooks.json
        #[arg(long = "id")]
        endpoint: Option<String>,
        #[arg(long, default_value = "close.test")]
        event: String,
        #[arg(long, default_value = "hello from close")]
        message: String,
        #[arg(long)]
        json: bool,
    },
    /// Dispatch a local delivery (signs with the rule secret unless --signature is given)
    Trigger {
        id: String,
        #[arg(long)]
        event: Option<String>,
        #[arg(long, default_value = "{}")]
        body: String,
        #[arg(long)]
        signature: Option<String>,
        #[arg(long)]
        json: bool,
    },
    /// List durable notifications
    Notifications {
        #[arg(long)]
        unread: bool,
        #[arg(long)]
        json: bool,
    },
    /// Mark one (or all) notification(s) read
    Read {
        id: Option<String>,
        #[arg(long)]
        all: bool,
        #[arg(long)]
        json: bool,
    },
}

#[derive(Subcommand, Debug)]
enum AutomationAction {
    /// List scheduled tasks (same as `close schedule list`)
    Schedules {
        #[arg(long)]
        active: bool,
        #[arg(long)]
        inactive: bool,
        #[arg(long, default_value_t = 50)]
        limit: usize,
        #[arg(long, default_value_t = 0)]
        offset: usize,
        #[arg(long)]
        json: bool,
    },
    /// Show the session goal (same as `close goal show`)
    Goals {
        #[arg(long)]
        session: Option<String>,
        #[arg(long)]
        json: bool,
    },
    /// List shared team tasks (same as `close team list`)
    Team {
        #[arg(long)]
        root: Option<String>,
        #[arg(long)]
        status: Option<String>,
        #[arg(long)]
        owner: Option<String>,
        #[arg(long)]
        ready: bool,
        #[arg(long)]
        json: bool,
    },
    /// List workflow definitions and recent runs (same as `close workflow list`)
    Workflows {
        #[arg(long)]
        json: bool,
    },
    /// List webhook rules and unread notifications (same as `close webhook list`)
    Webhooks {
        #[arg(long)]
        json: bool,
    },
}

#[derive(Subcommand, Debug)]
enum ImAction {
    /// List configured IM channels
    List,
    /// Send a text message to a configured channel
    Send { channel: String, text: String },
}

#[derive(Subcommand, Debug)]
enum ItemAction {
    /// Stop one dispatched task of an item (runs locally when the app is closed)
    Cancel {
        /// Item id (or unique prefix)
        id: String,
        /// Worker session id of the task
        session: String,
    },
    /// Mark an item todo / in_progress / done
    Status {
        /// Item id (or unique prefix)
        id: String,
        /// todo | in_progress | done
        status: String,
    },
    /// Every item, newest first
    List {
        #[arg(long)]
        json: bool,
    },
    /// One item with its tasks and its brief
    Show {
        /// Item id (the 8-char prefix printed by `list` is enough only when unique;
        /// pass the full id otherwise)
        id: String,
        #[arg(long)]
        json: bool,
    },
    /// Create an item (works with the app closed)
    New {
        #[arg(long)]
        title: String,
        #[arg(long, default_value = "")]
        goal: String,
        /// Local project folder this item points at
        #[arg(long, default_value = "")]
        cwd: String,
    },
    /// Dispatch a task from an item to a NEW session (runs locally when the app is closed)
    Dispatch {
        id: String,
        #[arg(long)]
        title: String,
        #[arg(long, default_value = "")]
        prompt: String,
        /// Wait for the task to finish and print its status and result
        #[arg(long)]
        wait: bool,
    },
    /// Stop EVERY dispatched task of an item (unified pause; queued and running)
    StopAll {
        /// Item id (or unique prefix)
        id: String,
        /// Machine-readable JSON
        #[arg(long)]
        json: bool,
    },
}

#[derive(Subcommand, Debug)]
enum MissionAction {
    /// Every Atelier mission on this machine (ledger-only, no GUI needed)
    List {
        #[arg(long)]
        json: bool,
    },
    /// One mission: contracts, leases, witnesses, receipts, queue
    Show {
        /// Mission id (m-...)
        id: String,
        #[arg(long)]
        json: bool,
    },
    /// Create a mission with explicit contract cards from a JSON file (or - for stdin)
    #[command(name = "new", alias = "create", alias = "commission")]
    New {
        /// Goal for the mission
        goal: String,
        /// Path to a JSON file (or - for stdin) with {"contracts":[...]} (or {"tasks":[...]})
        #[arg(long)]
        contracts: String,
        /// Workspace directory (default: current directory)
        #[arg(long)]
        workspace: Option<String>,
        /// Token budget (0 = unlimited)
        #[arg(long, default_value_t = 0)]
        max_tokens: u64,
        /// Maximum deterministic checks (0 = unlimited)
        #[arg(long, default_value_t = 0)]
        max_checks: u32,
        /// Wall-clock budget in seconds
        #[arg(long, default_value_t = 1800)]
        wall_secs: u64,
        #[arg(long)]
        json: bool,
    },
    /// Contract DAG: nodes, dependencies, status, risk and attempts
    Dag {
        id: String,
        #[arg(long)]
        json: bool,
    },
    /// Results and deliverables per contract: changed files, artifacts, checks, witnesses
    Deliverables {
        id: String,
        #[arg(long)]
        json: bool,
    },
    /// Record a risk-tier approval (L0..L4) for one contract before close super forges it
    Approve {
        id: String,
        contract_id: String,
        /// Tier to approve: L0..L4
        #[arg(long, default_value = "L4")]
        tier: String,
        /// Approver recorded in the ledger
        #[arg(long, default_value = "cli")]
        by: String,
    },
    /// Bounded text read of a mission (default 4000 chars, hard cap 20000)
    Read {
        id: String,
        #[arg(long, default_value_t = 4000)]
        limit: usize,
        #[arg(long)]
        json: bool,
    },
    /// The last N ledger events of a mission
    Events {
        id: String,
        #[arg(long, default_value_t = 50)]
        limit: usize,
        #[arg(long)]
        json: bool,
    },
    /// Stop a mission: release live leases and record MissionStopped
    Stop {
        id: String,
        #[arg(long, default_value = "")]
        reason: String,
    },
    /// Pause a mission: record MissionPaused; no new leases until resumed
    Pause {
        id: String,
        #[arg(long, default_value = "")]
        reason: String,
    },
    /// Resume a paused mission (re-run the same goal with close super to continue)
    Resume {
        id: String,
    },
    /// Local memory promotion queue (pending proposals; never auto-written to global memory)
    Promotions {
        /// Mission id; omit for every mission
        id: Option<String>,
        #[arg(long)]
        json: bool,
    },
}

#[derive(Subcommand, Debug)]
enum UpdateAction {
    /// Show the running app's update state (same snapshot as the update chip)
    Status {
        /// Machine-readable JSON
        #[arg(long)]
        json: bool,
    },
    /// Start downloading/verifying/staging an update in the running app
    Download {
        /// Platform key to download (default: this machine's)
        #[arg(long)]
        platform: Option<String>,
        /// Machine-readable JSON
        #[arg(long)]
        json: bool,
    },
    /// Cancel an update download in flight
    Cancel {
        /// Machine-readable JSON
        #[arg(long)]
        json: bool,
    },
    /// Ask the release source whether a newer version exists for this machine
    Check {
        /// Machine-readable JSON
        #[arg(long)]
        json: bool,
    },
    /// Download, verify and hand the swap to the running app's helper.
    /// The app performs the swap itself: it owns the install path and the pid
    /// the helper must wait for, and a CLI started from a shell is not the
    /// process that gets replaced.
    Install {
        /// Platform key to install (default: this machine's)
        #[arg(long)]
        platform: Option<String>,
    },
    /// v3.0.6: sign a release manifest (latest.json) with the key on THIS
    /// machine. The signature covers blake3 of the canonical document — the
    /// exact bytes the updater verifies — and is written back into the file,
    /// so what you publish is what was signed. An unsigned manifest is
    /// refused by every client.
    Sign {
        /// Path to latest.json
        path: String,
    },
}

#[derive(Subcommand, Debug)]
enum PluginAction {
    /// Install a `.wasm` plugin. REQUIRES a detached `<path>.sig` that verifies
    /// against a trusted key; a missing/mismatching signature is rejected.
    Add {
        /// Path to the `.wasm` file (a sibling `<path>.sig` must exist)
        path: String,
    },
    /// Install a plugin: a local directory/wasm path, or a market plugin name
    /// (name or name@version) from a local index (--index or configured source).
    Install {
        /// Local path or market plugin name (name[@version])
        path: String,
        /// Local market index path
        #[arg(long)]
        index: Option<String>,
        /// Exact version to install from the market
        #[arg(long)]
        version: Option<String>,
        /// Confirm installing an unsigned local artifact (wasm or manifest with hooks).
        #[arg(long)]
        allow_unsigned_local: bool,
    },
    /// List installed plugins (wasm modules and manifest plugins)
    List,
    /// Remove a plugin by its exact id (deletes that plugin's <id>_<ver>.wasm,
    /// <id>.json, <id>.hash and <id>.sig; other plugins are untouched)
    Remove { id: String },
    /// Show a plugin's size + blake3 hash
    Info { id: String },
    /// Generate an ed25519 signing keypair on THIS machine.
    /// The private key is written to ~/.close-code/plugins/keys/id_ed25519 and is
    /// NEVER part of the repository.
    Keygen,
    /// Sign a `.wasm` plugin with the local private key (writes `<path>.sig`)
    Sign {
        /// Path to the `.wasm` file
        path: String,
    },
    /// Search configured local market indexes (or one with --index)
    Search {
        /// Search text (empty lists every plugin)
        query: String,
        /// Local market index path
        #[arg(long)]
        index: Option<String>,
        #[arg(long, default_value = "en")]
        locale: String,
        #[arg(long)]
        category: Option<String>,
        #[arg(long = "label")]
        label: Vec<String>,
        /// index | relevance | published | key:<id>
        #[arg(long, default_value = "relevance")]
        sort: String,
        #[arg(long, default_value_t = 0)]
        offset: usize,
        #[arg(long, default_value_t = 20)]
        limit: usize,
        #[arg(long)]
        json: bool,
    },
    /// Show every version of one market plugin
    Detail {
        name: String,
        #[arg(long)]
        index: Option<String>,
        #[arg(long)]
        json: bool,
    },
    /// Upgrade installed market plugins to the newest compatible version
    Update {
        /// Plugin name (omit to check every installed market plugin)
        name: Option<String>,
        #[arg(long)]
        index: Option<String>,
        /// Confirm upgrading with an unsigned local artifact (wasm or manifest with hooks).
        #[arg(long)]
        allow_unsigned_local: bool,
    },
    /// Enable an installed extension
    Enable { id: String },
    /// Disable an installed extension (kept installed, not loaded)
    Disable { id: String },
    /// List installed extensions with versions (JSON)
    ListJson,
    /// Configure local market index sources (--add / --remove)
    Source {
        #[arg(long)]
        add: Option<String>,
        #[arg(long)]
        remove: Option<String>,
    },
    /// Show service-tree plugin states and installed plugins
    Status {
        /// Machine-readable JSON
        #[arg(long)]
        json: bool,
    },
}

#[derive(Subcommand, Debug)]
enum ProfileAction {
    /// Show the composed profile layers, rows and warnings
    Show {
        /// Machine-readable JSON
        #[arg(long)]
        json: bool,
    },
    /// Recompose and validate the profile now (manual hot reload)
    Reload {
        /// Machine-readable JSON
        #[arg(long)]
        json: bool,
    },
    /// Print shipped profile templates and bundle lists
    Templates {
        /// Machine-readable JSON
        #[arg(long)]
        json: bool,
    },
    /// Enable or disable one plugin row via the profile patch
    Toggle {
        /// Plugin row id (e.g. service-mcp)
        id: String,
        /// Module/name assertion written into the patch row
        #[arg(long)]
        name: Option<String>,
        /// Enable the row (default: disable)
        #[arg(long, conflicts_with = "disable")]
        enable: bool,
        /// Disable the row (explicit; the default)
        #[arg(long)]
        disable: bool,
        /// Machine-readable JSON
        #[arg(long)]
        json: bool,
    },
}

/// v1.0.117 (M6): eval subcommands.
#[derive(Subcommand, Debug)]
enum EvalAction {
    /// Run every task (or one with --only) and emit the report
    Run {
        /// Run a single task id
        #[arg(long)]
        only: Option<String>,
        /// Write the JSON report here
        #[arg(long)]
        json: Option<String>,
        /// Provider id to use
        #[arg(long, default_value = "auto")]
        provider: String,
        /// Hard cap on agent steps per task
        #[arg(long, default_value_t = 6)]
        steps: usize,
    },
}

/// v5.3.1: the user-visible git worktrees (the Close pool under the data
/// directory). Creating one never touches the main checkout; removing one is
/// refused while it holds work that is not merged anywhere.
#[derive(Subcommand, Debug)]
enum WorktreeAction {
    /// List the repository's git worktrees, marking the Close pool ones
    List {
        /// Repository directory (default: the current directory)
        #[arg(long, default_value = ".")]
        dir: String,
        /// Machine-readable JSON
        #[arg(long)]
        json: bool,
    },
    /// Create (or reuse) a worktree in the Close pool
    New {
        /// Worktree name; it becomes the directory name and the branch suffix
        #[arg(long, value_name = "NAME")]
        name: String,
        /// Branch name (default: close/wt/<name>)
        #[arg(long, value_name = "BRANCH")]
        branch: Option<String>,
        /// Commit-ish the worktree starts at (default: HEAD)
        #[arg(long, value_name = "REF")]
        base_ref: Option<String>,
        /// Repository directory (default: the current directory)
        #[arg(long, default_value = ".")]
        dir: String,
        /// Machine-readable JSON
        #[arg(long)]
        json: bool,
    },
    /// Show what one pool worktree changed against its fork point
    Status {
        /// Worktree name in the pool
        #[arg(long, value_name = "NAME")]
        name: String,
        /// Repository directory (default: the current directory)
        #[arg(long, default_value = ".")]
        dir: String,
        /// Machine-readable JSON
        #[arg(long)]
        json: bool,
    },
    /// Remove a pool worktree (refused while it holds unmerged work)
    Remove {
        /// Worktree name in the pool
        #[arg(long, value_name = "NAME")]
        name: String,
        /// Remove even when the worktree is dirty or holds unmerged commits
        #[arg(long)]
        force: bool,
        /// Repository directory (default: the current directory)
        #[arg(long, default_value = ".")]
        dir: String,
        /// Machine-readable JSON
        #[arg(long)]
        json: bool,
    },
}

/// v1.0.117 (M4): manual inspection of the capability layer.
#[derive(Subcommand, Debug)]
enum SandboxAction {
    /// Print the active tier, capability, backend, enforcement and trust matrix
    Show {
        /// Machine-readable JSON
        #[arg(long, default_value_t = false)]
        json: bool,
    },
    /// Run one command through the sandbox and report ALLOWED/DENIED
    Check {
        /// POSIX shell command to run (sh -c <cmd>)
        #[arg(long)]
        cmd: String,
        /// Machine-readable JSON
        #[arg(long, default_value_t = false)]
        json: bool,
    },
    /// Confine and run a command on a remote host over SSH (reference sandbox-ssh)
    Ssh {
        /// SSH host (alias or user@host)
        #[arg(long)]
        host: String,
        /// Absolute directory ON THE REMOTE HOST that bounds workspace-write
        #[arg(long)]
        dir: String,
        /// POSIX shell command to run on the remote host
        #[arg(long)]
        cmd: String,
    },
    /// Hidden remote helper: reads one JSON request on stdin, prints JSON facts
    #[command(name = "__remote-sandbox", hide = true)]
    RemoteSandbox,
}

/// v3.2: permission preset inspection / switching (reference permission-presets).
#[derive(Subcommand, Debug)]
enum PermissionAction {
    /// Command-prefix allow/deny rules (the table the Settings > Safety panel edits)
    Rules {
        #[command(subcommand)]
        action: PermissionRulesAction,
    },
    /// Show the current/default preset, effective bundle and catalog
    Show {
        /// Machine-readable JSON
        #[arg(long, default_value_t = false)]
        json: bool,
    },
    /// Print the selectable preset catalog for the current project
    Catalog {
        /// Machine-readable JSON
        #[arg(long, default_value_t = false)]
        json: bool,
    },
    /// Switch the default preset for future sessions (writes config.toml)
    Use {
        /// Preset name from the catalog (read-only | workspace-write | danger-full-access | custom)
        preset: String,
    },
}

/// v3.2: project trust management.
#[derive(Subcommand, Debug)]
enum TrustAction {
    /// List recorded project trust levels
    List {
        /// Machine-readable JSON
        #[arg(long, default_value_t = false)]
        json: bool,
    },
    /// Show the trust level for one project directory
    Show {
        /// Project directory (default: current directory)
        #[arg(default_value = ".")]
        path: String,
        /// Machine-readable JSON
        #[arg(long, default_value_t = false)]
        json: bool,
    },
    /// Trust or untrust one project directory
    Set {
        /// Project directory
        path: String,
        /// trusted | untrusted
        level: String,
    },
    /// Remove a project's explicit trust record (falls back to untrusted)
    Clear {
        /// Project directory
        path: String,
    },
}

#[derive(Subcommand, Debug)]
enum ModelsAction {
    /// List configured models and mark the active one
    List,
    /// Ask an endpoint which models this key can call
    Discover {
        /// Native wire: openai | anthropic | gemini
        #[arg(long, default_value = "openai")]
        wire: String,
        /// Provider base URL
        #[arg(long)]
        base_url: String,
        /// API key (blank reuses the stored key for the same base URL)
        #[arg(long, default_value = "")]
        api_key: String,
        /// Machine-readable JSON
        #[arg(long, default_value_t = false)]
        json: bool,
    },
    /// Add or update a model profile
    Add {
        /// Profile name (also the switch key)
        #[arg(long)]
        name: String,
        /// Vendor id (blank = detect from the base URL)
        #[arg(long, default_value = "")]
        vendor: String,
        /// Provider base URL
        #[arg(long)]
        base_url: String,
        /// API key (blank reuses the stored key for the same name)
        #[arg(long, default_value = "")]
        api_key: String,
        /// Wire model id, e.g. claude-sonnet-4-20250514
        #[arg(long)]
        model: String,
        /// Native wire: openai | anthropic | gemini
        #[arg(long, default_value = "openai")]
        wire: String,
        /// Context window in tokens (0 = auto)
        #[arg(long, default_value_t = 0)]
        context: u64,
        /// Declare the model vision-capable
        #[arg(long, default_value_t = false)]
        vision: bool,
        /// Declare the model video-capable (enables read_media video input)
        #[arg(long, default_value_t = false)]
        video: bool,
        /// Declare the model audio-capable (enables read_media audio input)
        #[arg(long, default_value_t = false)]
        audio: bool,
        /// Make this profile active immediately
        #[arg(long, default_value_t = false)]
        activate: bool,
    },
    /// Activate a saved profile by name
    Use {
        /// Profile name
        name: String,
    },
    /// Remove a saved profile
    Remove {
        /// Profile name
        name: String,
    },
    /// Edit a saved profile (endpoint, model, wire, context, capability toggles)
    Edit {
        /// Profile name
        name: String,
        /// Vendor id (blank keeps the current one)
        #[arg(long)]
        vendor: Option<String>,
        /// Provider base URL
        #[arg(long)]
        base_url: Option<String>,
        /// API key (blank keeps the stored key)
        #[arg(long)]
        api_key: Option<String>,
        /// Wire model id
        #[arg(long)]
        model: Option<String>,
        /// Native wire: openai | anthropic | gemini | auto
        #[arg(long)]
        wire: Option<String>,
        /// Context window in tokens (0 = auto)
        #[arg(long)]
        context: Option<u64>,
        /// Vision capability: on|off (omit the value for on)
        #[arg(long, num_args = 0..=1, default_missing_value = "on", value_name = "on|off")]
        vision: Option<String>,
        /// Video capability: on|off (omit the value for on)
        #[arg(long, num_args = 0..=1, default_missing_value = "on", value_name = "on|off")]
        video: Option<String>,
        /// Audio capability: on|off (omit the value for on)
        #[arg(long, num_args = 0..=1, default_missing_value = "on", value_name = "on|off")]
        audio: Option<String>,
        /// Make this profile active immediately
        #[arg(long, default_value_t = false)]
        activate: bool,
    },
}

#[derive(Subcommand, Debug)]
enum McpAction {
    /// Serve Close's built-in tools over MCP stdio (for external agents)
    #[command(name = "serve")]
    Serve {
        /// Use stdio transport (required; the only transport supported here)
        #[arg(long, default_value_t = false)]
        stdio: bool,
    },
    /// Connect configured servers and list status, tools and resources
    #[command(name = "list")]
    List {
        /// Machine-readable JSON (server views never include secret values)
        #[arg(long)]
        json: bool,
    },
    /// Add or replace a server in ~/.close-code/mcp.json
    Add {
        name: String,
        /// stdio command
        #[arg(long)]
        command: Option<String>,
        /// stdio argument (repeatable)
        #[arg(long = "arg", allow_hyphen_values = true)]
        arg: Vec<String>,
        /// HTTP endpoint URL (SSE by default, or streamable HTTP with --transport http)
        #[arg(long)]
        url: Option<String>,
        /// Transport: sse | http | streamable-http
        #[arg(long)]
        transport: Option<String>,
        /// HTTP header KEY=VALUE (repeatable)
        #[arg(long = "header")]
        header: Vec<String>,
        /// stdio environment KEY=VALUE (repeatable)
        #[arg(long = "env")]
        env: Vec<String>,
        /// Per-request timeout in milliseconds
        #[arg(long)]
        timeout_ms: Option<u64>,
        /// Startup/connect timeout in milliseconds
        #[arg(long)]
        startup_timeout_ms: Option<u64>,
        /// stdio working directory
        #[arg(long)]
        cwd: Option<String>,
        /// Tool loading mode: eager | on-demand
        #[arg(long)]
        tool_loading: Option<String>,
    },
    /// Remove a configured server
    Remove { name: String },
    /// Enable a configured server
    Enable { name: String },
    /// Disable a server without deleting its configuration
    Disable { name: String },
    /// Probe one server without registering its tools
    Probe {
        name: String,
        #[arg(long)]
        json: bool,
    },
    /// Per-tool toggles: list, enable or disable one tool of a server
    Tool {
        #[command(subcommand)]
        action: McpToolAction,
    },
    /// List resources and resource templates of one server
    Resources {
        name: String,
        #[arg(long)]
        json: bool,
    },
}

#[derive(Subcommand, Debug)]
enum McpToolAction {
    /// List the tools of one server with their enabled/disabled state
    List {
        server: String,
        #[arg(long)]
        json: bool,
    },
    /// Enable one tool on a server
    Enable { server: String, tool: String },
    /// Disable one tool on a server without changing the server config
    Disable { server: String, tool: String },
}

fn main() {
    // v5.0.0: internal entry of a detached local Close worker (spawned by
    // `close item dispatch` without --wait). Never a CLI surface: intercepted
    // before argument parsing via an environment variable only we set.
    if std::env::var_os(close_cli::close_local::DETACHED_ENV).is_some() {
        if let Err(e) = close_cli::close_local::run_detached_worker_from_env() {
            eprintln!("close local worker: {e:#}");
            std::process::exit(1);
        }
        return;
    }
    // v4.3.0: every terminal entry (TUI, headless ask, serve, SDK/ACP) is the
    // CLI surface — GUI-only visualization/drawing/panel tools stay hidden from
    // the model unless [tools] cli_gui_tools = "show" overrides it.
    close_core::tool_surface::set_run_surface(close_core::tool_surface::RunSurface::Cli);
    if let Err(e) = run_cli() {
        let code = report_cli_error(&e);
        std::process::exit(code);
    }
}

/// Call the agent core (using the 6 built-in tools + any persisted self_evolve tools)
/// Choose a provider:
/// 1. the [model] section of the user-level ~/.close-code/config.toml takes precedence
/// 2. then preferred_id (matched against close.toml providers)
/// 3. otherwise the first provider
/// Per-run provider overrides for `close ask`.
///
/// v1.0.117: a relay that speaks native `/v1/messages` shows nothing in its
/// hostname, so `wire_api` has to be forcible from the command line. This is
/// what lets `scripts/verify-m1.sh` prove prompt caching without asking the
/// user to edit their config.
#[derive(Default)]
struct ProviderOverrides {
    wire: Option<String>,
    base_url: Option<String>,
    model: Option<String>,
}

/// How many SIGINT presses have landed since the handler was installed.
static SIGINT_PRESSES: std::sync::atomic::AtomicUsize = std::sync::atomic::AtomicUsize::new(0);

/// The disposition to put back when the turn is over.
#[cfg(unix)]
static SIGINT_PREVIOUS: std::sync::Mutex<Option<libc::sighandler_t>> = std::sync::Mutex::new(None);

/// Keeps the SIGINT handling alive for exactly one turn.
struct InterruptGuard {
    stop: Arc<std::sync::atomic::AtomicBool>,
    watcher: Option<std::thread::JoinHandle<()>>,
}

/// Everything `close ask` can be told on the command line (v3.2).
struct AskArgs<'a> {
    steps: usize,
    provider: &'a str,
    trace: bool,
    reasoning: bool,
    max_tokens: Option<u32>,
    overrides: ProviderOverrides,
    session: Option<&'a str>,
    json: bool,
    output_schema: Option<&'a str>,
    cd: Option<&'a str>,
    sandbox: Option<&'a str>,
    profile: Option<&'a str>,
    permission_mode: Option<&'a str>,
    approval_policy: Option<&'a str>,
    add_dirs: &'a [String],
    /// v5.3.1: run the turn inside a user-visible git worktree with this name.
    worktree: Option<&'a str>,
}

// ---- v1.1.13: the parity surface (everything the app can do, from a shell) ----

#[derive(Subcommand, Debug)]
enum SessionAction {
    /// List conversations, pinned first
    List {
        #[arg(long)]
        json: bool,
        /// v1.3.0: show the ARCHIVED conversations instead
        #[arg(long)]
        archived: bool,
    },
    /// v1.3.0: fork a conversation at a message boundary (source untouched)
    Fork {
        id: String,
        /// Message id to fork AT (omit = copy everything)
        #[arg(long)]
        from: Option<i64>,
    },
    /// v1.3.0: revert to just before a message (keeps a backup fork)
    Revert {
        id: String,
        #[arg(long)]
        from: i64,
    },
    /// v3.2: list files declared with the present tool for a conversation
    Deliverables {
        /// Conversation id (default: most recently updated session)
        #[arg(long)]
        id: Option<String>,
        /// Machine-readable JSON
        #[arg(long)]
        json: bool,
    },
    /// v1.3.0: archive a conversation (soft delete; messages are kept)
    Archive { id: String },
    /// v1.3.0: bring an archived conversation back
    Unarchive { id: String },
    /// Full-text search over conversation titles and messages (same engine as
    /// the GUI search box; `--json` prints the same envelope as the HTTP API)
    Search {
        query: String,
        /// Include archived conversations as well
        #[arg(long)]
        archived: bool,
        /// Search archived conversations only
        #[arg(long, conflicts_with = "archived")]
        only_archived: bool,
        /// Search conversation titles only
        #[arg(long, conflicts_with = "content")]
        title: bool,
        /// Search message content only
        #[arg(long, conflicts_with = "title")]
        content: bool,
        /// Inclusive ISO-8601 lower bound (YYYY-MM-DD or YYYY-MM-DDTHH:MM:SS)
        #[arg(long)]
        since: Option<String>,
        /// Inclusive ISO-8601 upper bound (YYYY-MM-DD or YYYY-MM-DDTHH:MM:SS)
        #[arg(long)]
        until: Option<String>,
        /// Maximum message hits to return (1-100)
        #[arg(long, default_value_t = 20)]
        limit: usize,
        /// Skip this many message hits (pagination)
        #[arg(long, default_value_t = 0)]
        offset: usize,
        #[arg(long)]
        json: bool,
    },
    /// Create a conversation
    New {
        #[arg(long)]
        title: Option<String>,
        /// v5.3.1: create (or reuse) a user-visible git worktree with this
        /// name and make it the conversation's working directory. The cwd is
        /// recorded with the session, so later runs of `close ask --session`
        /// resolve inside the worktree. Nothing is merged automatically.
        #[arg(long, value_name = "NAME")]
        worktree: Option<String>,
    },
    /// Print a conversation's messages
    Show {
        id: String,
        #[arg(long)]
        json: bool,
        /// Show only the window around this message id (as printed by search)
        #[arg(long)]
        at: Option<i64>,
    },
    /// Retitle a conversation
    Rename { id: String, title: String },
    /// Pin to the top of the sidebar
    Pin { id: String },
    /// Unpin
    Unpin { id: String },
    /// Delete a conversation and its messages
    Delete { id: String },
    /// Drop messages from an id onwards (the app's "delete from here")
    Truncate {
        id: String,
        #[arg(long)]
        from: i64,
    },
    /// v3.2: print the append-only session event log
    Log {
        id: String,
        /// Only events of this type (e.g. tool/result, checkpoint)
        #[arg(long = "type")]
        type_filter: Option<String>,
        /// Maximum events to print (newest last)
        #[arg(long)]
        limit: Option<usize>,
        #[arg(long)]
        json: bool,
    },
    /// v3.2: telemetry folded from the session event log
    #[command(name = "telemetry", alias = "stats")]
    Telemetry {
        id: String,
        #[arg(long)]
        json: bool,
    },
    /// v3.2: re-derive the projection from the event log and repair it
    Replay {
        id: String,
        #[arg(long)]
        json: bool,
    },
    /// Cancel the turn running in a conversation (requires the running app)
    Cancel {
        id: String,
    },
    /// v3.2: close interrupted session tails (unknown tool outcomes are not replayed)
    Recover {
        /// Session id (omit to recover every tail)
        id: Option<String>,
        #[arg(long)]
        json: bool,
    },
}

#[derive(Subcommand, Debug)]
enum SettingsAction {
    /// Print every setting
    Show {
        #[arg(long)]
        json: bool,
        /// Show credential fields in full (masked by default)
        #[arg(long)]
        reveal: bool,
    },
    /// Change one setting (validated before the file is written)
    Set { key: String, value: String },
}

#[derive(Subcommand, Debug)]
enum FilesAction {
    /// List a directory (default: the first allowed dir)
    Ls { path: Option<String> },
    /// Print a file with line numbers
    Cat { path: String },
}

#[derive(Subcommand, Debug)]
enum AdvisorAction {
    /// Show the configured advisor, its model, and whether it is independent
    Status,
    /// Ask the advisor one question (no worker agent involved)
    Ask {
        /// The question or decision to review
        question: String,
    },
    /// v1.2.0: switch the advisor. With no argument it lists the profiles and
    /// asks which one — the same picker the GUI pane is.
    Use {
        /// Profile name; omit for the interactive picker
        profile: Option<String>,
    },
    /// Turn the advisor off (config keeps the profile)
    Off,
    /// Turn the advisor on with the stored profile
    On,
}

#[derive(Subcommand, Debug)]
enum SkillAction {
    /// List installed skill packs (user + project)
    List,
    /// Print one pack's full procedure
    Show { name: String },
    /// Validate one pack directory, or every pack under a root
    Validate { dir: Option<String> },
    /// v4.1.0: show which installed skills the given request would trigger
    Match {
        /// Request text (quote it, or pass words separately)
        #[arg(required = true)]
        text: Vec<String>,
    },
}

// ---------------------------------------------------------------------------
// v1.5.0 Close — CLI parity with the GUI conversation
// ---------------------------------------------------------------------------

struct AppHandle {
    base: String,
    token: String,
    client: reqwest::blocking::Client,
}

/// How long a freshly POSTed download may stay in a non-busy state before the
/// CLI concludes the app never started it. The download runs on a background
/// thread the server spawns before answering, so a short grace covers the
/// scheduling window; it is far below any human-noticeable wait.
const UPDATE_POLL_START_GRACE: std::time::Duration = std::time::Duration::from_secs(2);

/// What the `update install` poll loop should do with one status snapshot.
///
/// The old loop only broke on `installing`/`rolled-back` or a non-empty
/// `error`; `idle`/`checking`/`available` with no error spun for the whole
/// hour-long deadline. Every one of those states means the download is NOT
/// running any more, so without an error it is still a failure the user must
/// see instead of a silent wait.
#[derive(Debug, PartialEq, Eq)]
enum UpdatePoll {
    Wait,
    Installing,
    Failed(String),
}

#[derive(Subcommand, Debug)]
enum MemoryAction {
    /// List stored memories (all scopes by default)
    List {
        /// Scope filter: all | global | project | project:<root> | session | session:<id>
        #[arg(long)]
        scope: Option<String>,
        #[arg(long, default_value_t = 50)]
        limit: usize,
        #[arg(long)]
        json: bool,
    },
    /// Remember a fact (same id updates in place)
    Add {
        text: String,
        #[arg(long)]
        id: Option<String>,
        #[arg(long)]
        scope: Option<String>,
        #[arg(long)]
        tags: Option<String>,
        #[arg(long)]
        json: bool,
    },
    /// Search across every scope (cross-session recall)
    Search {
        query: String,
        #[arg(long)]
        scope: Option<String>,
        #[arg(long, default_value_t = 10)]
        k: usize,
        #[arg(long)]
        json: bool,
    },
    /// Forget one memory by id
    Remove {
        id: String,
        #[arg(long)]
        json: bool,
    },
}

#[derive(Subcommand, Debug)]
enum AllowlistAction {
    /// List the rules
    List {
        #[arg(long)]
        json: bool,
    },
    /// Permanently allow a safety rule
    Add { rule: String },
    /// Remove a rule
    Remove { rule: String },
}

#[derive(Subcommand, Debug)]
enum ToolsAction {
    /// List persisted self-evolve tools (the Settings > Tools pane)
    Stored {
        #[arg(long)]
        json: bool,
    },
    /// Delete a persisted self-evolve tool (name or path inside the tools dir)
    Delete {
        /// Tool name or path
        tool: String,
    },
}

#[derive(Subcommand, Debug)]
enum VendorAction {
    /// List built-in and custom vendor presets
    List {
        #[arg(long)]
        json: bool,
    },
    /// Add or update a custom vendor preset
    Set {
        /// Stable id (starts with a lowercase letter; lowercase letters, digits, - or _)
        #[arg(long)]
        id: String,
        /// Display name
        #[arg(long)]
        label: Option<String>,
        /// Comma-separated host needles (URL fragments)
        #[arg(long)]
        hosts: Option<String>,
        /// Endpoint kind: cloud | relay | local
        #[arg(long)]
        kind: Option<String>,
        /// Thinking dialect name (see `close vendor list --json` wire_options)
        #[arg(long)]
        wire: Option<String>,
        /// API format: auto | openai | anthropic | gemini
        #[arg(long)]
        wire_api: Option<String>,
        /// Endpoint path prefix (e.g. /api/v1)
        #[arg(long)]
        path_prefix: Option<String>,
        /// I run this endpoint myself (on|off)
        #[arg(long, num_args = 0..=1, default_missing_value = "on", value_name = "on|off")]
        self_managed: Option<String>,
        /// Default reasoning effort
        #[arg(long)]
        default_effort: Option<String>,
        /// Allowed effort subset (comma-separated)
        #[arg(long)]
        efforts: Option<String>,
        /// Context window in tokens
        #[arg(long)]
        context: Option<u64>,
        /// Vision capable by default (on|off)
        #[arg(long, num_args = 0..=1, default_missing_value = "on", value_name = "on|off")]
        vision: Option<String>,
        /// Machine-readable JSON
        #[arg(long)]
        json: bool,
    },
    /// Delete a custom vendor preset
    Delete {
        /// Preset id
        id: String,
        #[arg(long)]
        json: bool,
    },
}

#[derive(Subcommand, Debug)]
enum ImageAction {
    /// Show the image-generation endpoint settings (key never echoed)
    Show {
        #[arg(long)]
        json: bool,
    },
    /// Update the [image] section (only the fields passed change)
    Set {
        /// Endpoint base URL
        #[arg(long)]
        base_url: Option<String>,
        /// Model id
        #[arg(long)]
        model: Option<String>,
        /// Size, e.g. 1024x1024
        #[arg(long)]
        size: Option<String>,
        /// API key (blank keeps the stored key)
        #[arg(long)]
        api_key: Option<String>,
    },
    /// Make the same call the image tool makes and report the outcome
    Test {
        #[arg(long)]
        json: bool,
    },
}

#[derive(Subcommand, Debug)]
enum NetAction {
    /// Outbound network mode, allow list and limits
    Status {
        #[arg(long)]
        json: bool,
    },
    /// Recent outbound decisions recorded in this process
    Egress {
        /// How many trailing lines to show
        #[arg(long, default_value_t = 50)]
        limit: usize,
        #[arg(long)]
        json: bool,
    },
}

#[derive(Subcommand, Debug)]
enum PermissionRulesAction {
    /// Show the persisted allow/deny command-prefix table
    List {
        #[arg(long)]
        json: bool,
    },
    /// Replace the whole table (omitted columns are cleared)
    Set {
        /// Allow rule (repeatable): a command prefix that runs without asking
        #[arg(long = "allow", value_name = "RULE")]
        allow: Vec<String>,
        /// Deny rule (repeatable): a command prefix that is refused
        #[arg(long = "deny", value_name = "RULE")]
        deny: Vec<String>,
        #[arg(long)]
        json: bool,
    },
}

#[path = "cli/lang_cmd.rs"]
mod lang_cmd;
#[path = "cli/commands_ops.rs"]
mod commands_ops;
#[path = "cli/commands_session.rs"]
mod commands_session;
#[path = "cli/run.rs"]
mod run;

use commands_ops::ask;
use commands_ops::clear_legacy_model_for;
use commands_ops::cmd_advisor_use;
use commands_ops::cmd_auth;
use commands_ops::cmd_deliverables;
use commands_ops::cmd_worktree;
use commands_ops::cmd_eval;
use commands_ops::cmd_fix;
use commands_ops::cmd_guard;
use commands_ops::cmd_map;
use commands_ops::cmd_permission;
use commands_ops::cmd_plugin_status;
use commands_ops::cmd_profile;
use commands_ops::cmd_sandbox;
use commands_ops::cmd_services;
use commands_ops::cmd_trust;
use commands_ops::cmd_usage;
use commands_ops::cmd_web;
use commands_ops::evolve;
use commands_ops::format_tool_result;
use commands_ops::list_tools;
use commands_ops::models_add;
use commands_ops::models_discover;
use commands_ops::models_edit;
use commands_ops::models_list;
use commands_ops::models_remove;
use commands_ops::models_use;
use commands_ops::parse_sandbox_flag;
use commands_ops::policy_mode_danger;
use commands_ops::providers;
use commands_ops::read_secret;
use commands_ops::running_app;
use commands_ops::runtime_handle;
use commands_ops::sandbox_verdict;
use commands_ops::save_advisor;
use commands_ops::turn_metrics_line;
use commands_session::cmd_advisor;
use commands_session::cmd_attach;
use commands_session::cmd_close;
use commands_session::cmd_item_dispatch;
use commands_session::cmd_item_list;
use commands_session::cmd_item_new;
use commands_session::cmd_item_show;
use commands_session::cmd_memory;
use commands_session::cmd_skill;
use commands_session::cmd_tasks;
use commands_session::cmd_update_check;
use commands_session::cmd_update_install;
use commands_session::cmd_update_sign;
use commands_session::resolve_item_id;
use commands_session::tilde;
use commands_session::update_poll_decision;
use commands_session::write_atomic;
use run::assistant_row_text;
use run::cmd_app;
use run::cmd_export;
use run::ensure_configured;
use run::install_interrupt_cancel;
use run::load_config;
pub(crate) use run::plugin_add;
use run::plugin_info;
pub(crate) use run::plugin_install_dir;
use run::plugin_keygen;
use run::plugin_list;
use run::plugin_list_manifests;
use run::plugin_remove;
use run::plugin_sign;
use run::print_tool_trace;
use run::report_cli_error;
use run::resolve_app;
use run::run_agent;
pub(crate) use run::run_agent_in;
use run::run_cli;
use run::select_provider;
use run::self_test;
use run::synthetic_profile;
use run::tool_row_result;

#[cfg(test)]
#[path = "cli/update_poll_tests.rs"]
mod update_poll_tests;
#[cfg(test)]
#[path = "cli/v113_tests.rs"]
mod v113_tests;
