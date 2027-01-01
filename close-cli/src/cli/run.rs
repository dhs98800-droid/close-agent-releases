use super::*;

/// CLI-STYLE §6/§7: one error line, its detail lines, and a copyable hint.
/// The exit code separates usage (clap, 2), not-configured (3), capability
/// refusal (4) and upstream failure (5) from a plain runtime error (1).
pub(super) fn report_cli_error(e: &anyhow::Error) -> i32 {
    let st = style::Style::detect();
    let full = format!("{e:#}");
    let lower = full.to_ascii_lowercase();
    let capability = lower.contains("sandbox_unavailable")
        || ((lower.contains("sandbox") || lower.contains("capability"))
            && (lower.contains("refus")
                || lower.contains("denied")
                || lower.contains("blocked")
                || lower.contains("not allowed")));
    let upstream = lower.contains("provider error")
        || lower.contains("http 5")
        || lower.contains("http 429")
        || lower.contains("status 5")
        || lower.contains("connection refused")
        || lower.contains("connection reset")
        || lower.contains("error sending request")
        || lower.contains("request timed out");
    let mut lines = full.lines();
    let first = lines.next().unwrap_or("command failed");
    let prefix = if lower.starts_with("error:") {
        ""
    } else {
        "error: "
    };
    eprint!(
        "close: {} {prefix}{first}\n",
        st.paint(style::Color::Err, style::SYM_ERR)
    );
    for line in lines {
        let line = line.trim_end();
        if !line.is_empty() {
            eprint!("       {line}\n");
        }
    }
    eprint!("{}", st.note("hint: close --help"));
    if capability {
        4
    } else if upstream {
        5
    } else {
        1
    }
}

pub(super) fn run_cli() -> anyhow::Result<()> {
    // Logs go to stderr, and are coloured only when stderr is a terminal.
    // stdout belongs to the command itself: a WARN line there is not just a
    // stray escape sequence in a pipe (on a fresh HOME, `close providers` did
    // exactly that), it also corrupts machine-readable output such as --json.
    // This subscriber is the one ANSI writer outside `style.rs`.
    // v1.1.19: the writer is a factory, not a fixed stream, so the TUI can
    // point it at a file for the duration of the alternate screen. It used to
    // be `libc::dup2(2, log)` — the only reason this crate needed a Unix to
    // compile.
    tracing_subscriber::fmt()
        .with_env_filter(std::env::var("RUST_LOG").unwrap_or_else(|_| "warn".to_string()))
        .with_ansi(std::io::IsTerminal::is_terminal(&std::io::stderr()))
        .with_writer(log_sink::MakeSink)
        .init();

    // v3.0 R14-K: the R13-B key migration used to run here, before any command
    // parsed. It is a keychain WRITE on the startup path: on a re-signed build it
    // blocks behind an authorization prompt, so even "close --version" could
    // hang. Migration is now Settings > Safety > POST /api/settings/keyring/migrate.

    // Parse failures are reported, never swallowed. Before v1.1.10 every error
    // here was treated as "launched from Finder" and fell into the TUI, so
    // `close modles` (typo) opened a full-screen pane and the only trace left
    // was `Error: Device not configured (os error 6)` — clap's own hint was
    // discarded. The launcher contract (docs/CLI-LAUNCH-PLAN.md §5) has exactly
    // one meaning per entry point: no subcommand on a TTY is the TUI, anything
    // else that fails to parse exits 2 with clap's message.
    // Colour switches are resolved from argv and the environment *before*
    // parsing, because the help they must affect is printed by the parser.
    let argv: Vec<String> = std::env::args().collect();
    let colour_off = style::disabled_by_env(&argv);
    if colour_off {
        style::disable();
    }

    // v1.1.10: the help is dressed at runtime — a wordmark above `Usage:` and
    // worked examples below the flags — so a non-TTY keeps the plain template
    // that scripts and tests grep for.
    use clap::CommandFactory;
    let mut cmd = Cli::command();
    if colour_off {
        // Turning our own decoration off is not enough: clap colours `Usage:`,
        // the command name and the value placeholders itself, which is why
        // `--no-color --help` still emitted 53 escapes on 22 lines until this
        // line existed.
        cmd = cmd.color(clap::ColorChoice::Never);
    }
    style::decorate_help(&mut cmd, &style::Style::detect());
    let cli = match cmd
        .try_get_matches()
        .and_then(|m| Cli::from_arg_matches(&m))
    {
        Ok(cli) => cli,
        Err(e) => {
            use clap::error::ErrorKind::{DisplayHelp, DisplayVersion};
            e.print().ok();
            return match e.kind() {
                DisplayHelp | DisplayVersion => Ok(()),
                _ => std::process::exit(2),
            };
        }
    };

    let Some(command) = cli.command else {
        use std::io::IsTerminal;
        // Both ends must be a terminal. Checking only stdin drew the full-screen
        // UI into a redirected stdout (`close > out.txt`), so the file filled up
        // with cursor escapes and the user saw nothing (CLI-005).
        if std::io::stdin().is_terminal() && std::io::stdout().is_terminal() {
            return tui::run_tui();
        }
        let st = style::Style::detect();
        let lang = i18n::detect();
        eprint!("{}", style::wordmark(&st, env!("CARGO_PKG_VERSION")));
        eprintln!();
        eprintln!(
            "{} {}",
            st.paint(style::Color::Err, style::SYM_ERR),
            st.bold(&i18n::t(lang, "cli.noSubcommand"))
        );
        eprintln!();
        eprintln!("  {}", st.dim(&i18n::t(lang, "cli.helpHint")));
        eprintln!("  {}", st.dim(&i18n::t(lang, "cli.tuiHint")));
        std::process::exit(2);
    };

    match command {
        Command::App => cmd_app()?,
        Command::SelfTest => self_test()?,
        Command::Ask {
            task,
            steps,
            provider,
            trace,
            wire,
            base_url,
            model,
            reasoning,
            max_tokens,
            session,
            json,
            output_schema,
            cd,
            sandbox,
            profile,
            permission_mode,
            approval_policy,
            add_dirs,
            worktree,
        } => ask(
            &task,
            &AskArgs {
                steps,
                provider: &provider,
                trace,
                reasoning,
                max_tokens,
                overrides: ProviderOverrides {
                    wire,
                    base_url,
                    model,
                },
                session: session.as_deref(),
                json,
                output_schema: output_schema.as_deref(),
                cd: cd.as_deref(),
                sandbox: sandbox.as_deref(),
                profile: profile.as_deref(),
                permission_mode: permission_mode.as_deref(),
                approval_policy: approval_policy.as_deref(),
                add_dirs: &add_dirs,
                worktree: worktree.as_deref(),
            },
        )?,
        Command::Tools {
            action,
            all,
            guard,
            json,
        } => match action {
            Some(ToolsAction::Stored { json }) => gui_parity::cmd_tools_stored(json)?,
            Some(ToolsAction::Delete { tool }) => gui_parity::cmd_tools_delete(&tool)?,
            None => {
                if guard {
                    cmd_guard(json)?;
                } else {
                    list_tools(all)?;
                }
            }
        },
        Command::Vendor { action } => gui_parity::cmd_vendor(action)?,
        Command::Image { action } => gui_parity::cmd_image(action)?,
        Command::Net { action } => gui_parity::cmd_net(action)?,
        Command::Map {
            dir,
            budget,
            print,
            json,
        } => cmd_map(&dir, budget, print, json)?,
        Command::Sandbox { action } => cmd_sandbox(action)?,
        Command::Services { json } => cmd_services(json)?,
        Command::Profile { action } => cmd_profile(action)?,
        Command::Permission { action } => cmd_permission(action)?,
        Command::Trust { action } => cmd_trust(action)?,
        Command::Eval { action } => cmd_eval(action)?,
        Command::Fix {
            dir,
            test_cmd,
            task,
            rounds,
            provider,
        } => cmd_fix(&dir, &test_cmd, &task, rounds, &provider)?,
        Command::Evolve => evolve()?,
        Command::Providers => providers()?,
        Command::Models { action } => match action {
            ModelsAction::List => models_list()?,
            ModelsAction::Discover {
                wire,
                base_url,
                api_key,
                json,
            } => models_discover(&wire, &base_url, &api_key, json)?,
            ModelsAction::Add {
                name,
                vendor,
                base_url,
                api_key,
                model,
                wire,
                context,
                vision,
                video,
                audio,
                activate,
            } => models_add(
                &name, &vendor, &base_url, &api_key, &model, &wire, context, vision, video, audio,
                activate,
            )?,
            ModelsAction::Use { name } => models_use(&name)?,
            ModelsAction::Remove { name } => models_remove(&name)?,
            ModelsAction::Edit {
                name,
                vendor,
                base_url,
                api_key,
                model,
                wire,
                context,
                vision,
                video,
                audio,
                activate,
            } => models_edit(
                &name,
                vendor.as_deref(),
                base_url.as_deref(),
                api_key.as_deref(),
                model.as_deref(),
                wire.as_deref(),
                context,
                vision.as_deref(),
                video.as_deref(),
                audio.as_deref(),
                activate,
            )?,
        },
        Command::Usage { days, json } => cmd_usage(days, json)?,
        Command::Mcp { action } => match action {
            McpAction::Serve { stdio: _ } => {
                use close_core::tool::ToolRegistry;
                use close_core::tools::register_builtins;
                let reg = ToolRegistry::new();
                register_builtins(&reg);
                close_mcp::server::run_stdio(Arc::new(reg))?;
            }
            McpAction::List { json } => eco::mcp_list(json)?,
            McpAction::Add {
                name,
                command,
                arg,
                url,
                transport,
                header,
                env,
                timeout_ms,
                startup_timeout_ms,
                cwd,
                tool_loading,
            } => eco::mcp_add(eco::McpAddArgs {
                name,
                command,
                arg,
                url,
                transport,
                header,
                env,
                timeout_ms,
                startup_timeout_ms,
                cwd,
                tool_loading,
            })?,
            McpAction::Remove { name } => eco::mcp_remove(&name)?,
            McpAction::Enable { name } => eco::mcp_set_enabled(&name, true)?,
            McpAction::Disable { name } => eco::mcp_set_enabled(&name, false)?,
            McpAction::Probe { name, json } => eco::mcp_probe(&name, json)?,
            McpAction::Tool { action } => match action {
                McpToolAction::List { server, json } => eco::mcp_tool_list(&server, json)?,
                McpToolAction::Enable { server, tool } => {
                    eco::mcp_tool_toggle(&server, &tool, true)?
                }
                McpToolAction::Disable { server, tool } => {
                    eco::mcp_tool_toggle(&server, &tool, false)?
                }
            },
            McpAction::Resources { name, json } => eco::mcp_resources(&name, json)?,
        },
        Command::Plugin { action } => match action {
            PluginAction::Add { path } => plugin_add(&path)?,
            PluginAction::Install {
                path,
                index,
                version,
                allow_unsigned_local,
            } => eco::plugin_install(eco::PluginInstallArgs {
                path_or_name: path,
                index,
                version,
                allow_unsigned_local,
            })?,
            PluginAction::List => {
                plugin_list();
                plugin_list_manifests();
            }
            PluginAction::Remove { id } => plugin_remove(&id)?,
            PluginAction::Info { id } => plugin_info(&id)?,
            PluginAction::Keygen => plugin_keygen()?,
            PluginAction::Sign { path } => plugin_sign(&path)?,
            PluginAction::Status { json } => cmd_plugin_status(json)?,
            PluginAction::Search {
                query,
                index,
                locale,
                category,
                label,
                sort,
                offset,
                limit,
                json,
            } => eco::plugin_search(eco::PluginSearchArgs {
                query,
                index,
                locale,
                category,
                label,
                sort,
                offset,
                limit,
                json,
            })?,
            PluginAction::Detail { name, index, json } => {
                eco::plugin_detail_cmd(&name, index.as_deref(), json)?
            }
            PluginAction::Update {
                name,
                index,
                allow_unsigned_local,
            } => eco::plugin_update(name.as_deref(), index.as_deref(), allow_unsigned_local)?,
            PluginAction::Enable { id } => eco::plugin_set_enabled(&id, true)?,
            PluginAction::Disable { id } => eco::plugin_set_enabled(&id, false)?,
            PluginAction::ListJson => eco::plugin_list_json()?,
            PluginAction::Source { add, remove } => eco::plugin_source(add, remove)?,
        },
        Command::Office { action } => match action {
            OfficeAction::Convert {
                input,
                format,
                output,
            } => eco::office_convert(&input, &format, output.as_deref())?,
            OfficeAction::Render {
                input,
                pages,
                sheet,
                range,
                dpi,
                renderer,
                json,
            } => eco::office_render(eco::OfficeRenderArgs {
                input,
                pages,
                sheet,
                range,
                dpi,
                renderer,
                json,
            })?,
            OfficeAction::Recalculate {
                input,
                format,
                output,
            } => eco::office_recalculate(&input, &format, output.as_deref())?,
        },
        Command::Hooks { action } => match action {
            HooksAction::List { dir } => eco::hooks_list(&dir)?,
        },
        Command::Im { action } => match action {
            ImAction::List => eco::im_list()?,
            ImAction::Send { channel, text } => eco::im_send(&channel, &text)?,
        },
        Command::Subagents { json } => eco::subagents(json)?,
        Command::Attach { ps, json } => cmd_attach(ps, json)?,
        Command::Advisor { action } => cmd_advisor(action)?,
        Command::Skill { action } => cmd_skill(action)?,
        Command::Tasks { id, all } => cmd_tasks(id.as_deref(), all)?,
        Command::Export { format, session } => cmd_export(&format, &session)?,
        Command::Session { action } => match action {
            SessionAction::List { json, archived } => parity::session_list_with(json, archived)?,
            SessionAction::Fork { id, from } => parity::session_fork(&id, from)?,
            SessionAction::Revert { id, from } => parity::session_revert(&id, from)?,
            SessionAction::Archive { id } => parity::session_archive(&id, true)?,
            SessionAction::Unarchive { id } => parity::session_archive(&id, false)?,
            SessionAction::Search {
                query,
                archived,
                only_archived,
                title,
                content,
                since,
                until,
                limit,
                offset,
                json,
            } => {
                let scope = if title {
                    close_gui::db::SearchScope::Title
                } else if content {
                    close_gui::db::SearchScope::Content
                } else {
                    close_gui::db::SearchScope::All
                };
                parity::session_search(&parity::SessionSearchArgs {
                    query,
                    scope,
                    include_archived: archived || only_archived,
                    only_archived,
                    since,
                    until,
                    limit,
                    offset,
                    json,
                })?
            }
            SessionAction::New { title, worktree } => parity::session_new(title, worktree.as_deref())?,
            SessionAction::Show { id, json, at } => parity::session_show(&id, json, at)?,
            SessionAction::Rename { id, title } => parity::session_rename(&id, &title)?,
            SessionAction::Pin { id } => parity::session_pin(&id, true)?,
            SessionAction::Unpin { id } => parity::session_pin(&id, false)?,
            SessionAction::Delete { id } => parity::session_delete(&id)?,
            SessionAction::Truncate { id, from } => parity::session_truncate(&id, from)?,
            SessionAction::Deliverables { id, json } => cmd_deliverables(id, json)?,
            SessionAction::Log {
                id,
                type_filter,
                limit,
                json,
            } => parity::session_log(&id, type_filter.as_deref(), limit, json)?,
            SessionAction::Telemetry { id, json } => parity::session_telemetry(&id, json)?,
            SessionAction::Replay { id, json } => parity::session_replay(&id, json)?,
            SessionAction::Cancel { id } => gui_parity::cmd_session_cancel(&id)?,
            SessionAction::Recover { id, json } => parity::session_recover(id.as_deref(), json)?,
        },
        Command::Worktree { action } => cmd_worktree(action)?,
        Command::Memory { action } => cmd_memory(action)?,
        Command::Settings { action, json } => match action {
            None => parity::settings_show(json)?,
            // The parent `settings --json` and the subcommand's own
            // `show --json` are one switch: binding the inner flag alone
            // shadowed the parent, so `close settings --json show` printed the
            // human sheet.
            Some(SettingsAction::Show { json: inner, reveal }) => {
                parity::settings_show_with(json || inner, reveal)?
            }
            Some(SettingsAction::Set { key, value }) => parity::settings_set(&key, &value)?,
        },
        Command::Plan { session, json } => parity::plan_show(session.as_deref(), json)?,
        Command::Jobs { session, json } => parity::jobs_list(session.as_deref(), json)?,
        Command::Undo { task, path, json } => match task {
            Some(t) => parity::undo_apply(&t, path.as_deref(), json)?,
            None => parity::undo_list(json)?,
        },
        Command::Changes { recent, json } => parity::changes_list(recent, json)?,
        Command::Files { action } => match action {
            FilesAction::Ls { path } => parity::files_ls(path.as_deref())?,
            FilesAction::Cat { path } => parity::files_cat(&path)?,
        },
        Command::Allowlist { action } => match action {
            None => parity::allowlist_list(false)?,
            Some(AllowlistAction::List { json }) => parity::allowlist_list(json)?,
            Some(AllowlistAction::Add { rule }) => parity::allowlist_add(&rule)?,
            Some(AllowlistAction::Remove { rule }) => parity::allowlist_remove(&rule)?,
        },
        Command::Update { action } => match action {
            UpdateAction::Status { json } => gui_parity::cmd_update_status(json)?,
            UpdateAction::Download { platform, json } => {
                gui_parity::cmd_update_download(platform.as_deref(), json)?
            }
            UpdateAction::Cancel { json } => gui_parity::cmd_update_cancel(json)?,
            UpdateAction::Check { json } => cmd_update_check(json)?,
            UpdateAction::Install { platform } => cmd_update_install(platform.as_deref())?,
            UpdateAction::Sign { path } => cmd_update_sign(&path)?,
        },
        Command::Super {
            goal,
            no_verify,
            json,
            rework,
            resume: _,
            max_parallel,
            slice_tokens,
            approve_risk,
            yes,
            offline,
            provider,
            inspector_provider,
            pause,
            stop,
        } => close_cli::super_agent::cmd_super_with(
            &goal,
            close_cli::super_agent::SuperOptions {
                verify: !no_verify,
                json,
                rework,
                max_parallel,
                slice_tokens,
                approve_risk,
                yes,
                offline,
                provider,
                inspector_provider,
                pause,
                stop,
            },
        )?,
        Command::Mission { action } => match action {
            MissionAction::List { json } => close_cli::super_agent::mission_cli_list(json)?,
            MissionAction::Show { id, json } => close_cli::super_agent::mission_cli_show(&id, json)?,
            MissionAction::New { goal, contracts, workspace, max_tokens, max_checks, wall_secs, json } => {
                close_cli::super_agent::mission_cli_new(
                    &goal,
                    &contracts,
                    workspace.as_deref(),
                    max_tokens,
                    max_checks,
                    wall_secs,
                    json,
                )?
            }
            MissionAction::Dag { id, json } => close_cli::super_agent::mission_cli_dag(&id, json)?,
            MissionAction::Deliverables { id, json } => {
                close_cli::super_agent::mission_cli_deliverables(&id, json)?
            }
            MissionAction::Approve { id, contract_id, tier, by } => {
                close_cli::super_agent::mission_cli_approve(&id, &contract_id, &tier, &by)?
            }
            MissionAction::Read { id, limit, json } => close_cli::super_agent::mission_cli_read(&id, limit, json)?,
            MissionAction::Events { id, limit, json } => close_cli::super_agent::mission_cli_events(&id, limit, json)?,
            MissionAction::Stop { id, reason } => close_cli::super_agent::mission_cli_stop(&id, &reason)?,
            MissionAction::Pause { id, reason } => close_cli::super_agent::mission_cli_pause(&id, &reason)?,
            MissionAction::Resume { id } => close_cli::super_agent::mission_cli_resume(&id)?,
            MissionAction::Promotions { id, json } => {
                close_cli::super_agent::mission_cli_promotions(id.as_deref(), json)?
            }
        },
        Command::Close {
            goal,
            new,
            status,
            wait,
            json,
        } => cmd_close(goal.as_deref(), new, status, wait, json)?,
        Command::Item { action } => match action {
            ItemAction::Cancel { id, session } => gui_parity::cmd_item_cancel(&id, &session)?,
            ItemAction::Status { id, status } => gui_parity::cmd_item_status(&id, &status)?,
            ItemAction::List { json } => cmd_item_list(json)?,
            ItemAction::Show { id, json } => cmd_item_show(&id, json)?,
            ItemAction::New { title, goal, cwd } => cmd_item_new(&title, &goal, &cwd)?,
            ItemAction::Dispatch {
                id,
                title,
                prompt,
                wait,
            } => cmd_item_dispatch(&id, &title, &prompt, wait)?,
            ItemAction::StopAll { id, json } => gui_parity::cmd_item_stop_all(&id, json)?,
        },
        Command::Schedule { action } => match action {
            ScheduleAction::List {
                active,
                inactive,
                limit,
                offset,
                json,
            } => automation_cli::schedule_list(active, inactive, limit, offset, json)?,
            ScheduleAction::View { id, json } => automation_cli::schedule_view(&id, json)?,
            ScheduleAction::Create {
                title,
                prompt,
                rrule,
                after,
                every,
                at,
                daily,
                weekly,
                weekdays,
                cron,
                timezone,
                target,
                session,
                json,
            } => {
                let timing = automation_cli::build_timing(
                    rrule, after, every, at, daily, weekly, weekdays, cron, timezone,
                )?;
                automation_cli::schedule_create(
                    &title,
                    &prompt,
                    timing,
                    &target,
                    session.as_deref(),
                    json,
                )?
            }
            ScheduleAction::Edit {
                id,
                title,
                prompt,
                rrule,
                after,
                every,
                at,
                daily,
                weekly,
                weekdays,
                cron,
                timezone,
                target,
                pause,
                resume,
                expected_updated_at,
                session,
                json,
            } => {
                let timing = automation_cli::build_timing(
                    rrule, after, every, at, daily, weekly, weekdays, cron, timezone,
                )
                .ok();
                automation_cli::schedule_edit(
                    &id,
                    title,
                    prompt,
                    timing,
                    target,
                    pause,
                    resume,
                    expected_updated_at.as_deref(),
                    session.as_deref(),
                    json,
                )?
            }
            ScheduleAction::Delete {
                id,
                expected_updated_at,
                json,
            } => automation_cli::schedule_delete(&id, expected_updated_at.as_deref(), json)?,
            ScheduleAction::Run { id, json } => automation_cli::schedule_run(&id, json)?,
            ScheduleAction::Tick { json } => automation_cli::schedule_tick(json)?,
            ScheduleAction::History { id, json } => automation_cli::schedule_history(&id, json)?,
        },
        Command::Goal { action } => match action {
            GoalAction::Show { session, json } => {
                automation_cli::goal_show(session.as_deref(), json)?
            }
            GoalAction::Create {
                objective,
                max_rounds,
                session,
                json,
            } => automation_cli::goal_create(session.as_deref(), &objective, max_rounds, json)?,
            GoalAction::Edit {
                objective,
                max_rounds,
                session,
                json,
            } => automation_cli::goal_edit(
                session.as_deref(),
                objective.as_deref(),
                max_rounds,
                json,
            )?,
            GoalAction::Pause { session, json } => {
                automation_cli::goal_transition(session.as_deref(), "pause", None, None, json)?
            }
            GoalAction::Resume { session, json } => {
                automation_cli::goal_transition(session.as_deref(), "resume", None, None, json)?
            }
            GoalAction::Complete { session, json } => {
                automation_cli::goal_transition(session.as_deref(), "complete", None, None, json)?
            }
            GoalAction::Block {
                code,
                message,
                session,
                json,
            } => automation_cli::goal_transition(
                session.as_deref(),
                "block",
                Some(&code),
                Some(&message),
                json,
            )?,
            GoalAction::Clear { session, json } => {
                automation_cli::goal_transition(session.as_deref(), "clear", None, None, json)?
            }
            GoalAction::Drive {
                session,
                rounds,
                provider,
                json,
            } => automation_cli::goal_drive(session.as_deref(), rounds, &provider, json)?,
        },
        Command::Team { action } => match action {
            TeamAction::Enable { root, json } => {
                automation_cli::team_enable(root.as_deref(), true, json)?
            }
            TeamAction::Disable { root, json } => {
                automation_cli::team_enable(root.as_deref(), false, json)?
            }
            TeamAction::List {
                root,
                status,
                owner,
                ready,
                json,
            } => automation_cli::team_list(
                root.as_deref(),
                status.as_deref(),
                owner.as_deref(),
                ready,
                json,
            )?,
            TeamAction::Create {
                subject,
                description,
                blocked_by,
                write_scopes,
                root,
                json,
            } => automation_cli::team_create(
                root.as_deref(),
                &subject,
                &description,
                &blocked_by,
                &write_scopes,
                json,
            )?,
            TeamAction::Show { id, root, json } => {
                automation_cli::team_show(root.as_deref(), &id, json)?
            }
            TeamAction::Update {
                id,
                expected_revision,
                action,
                subject,
                description,
                blocked_by,
                write_scopes,
                owner,
                caller,
                root,
                json,
            } => automation_cli::team_update(
                automation_cli::TeamUpdateArgs {
                    root,
                    id,
                    expected_revision,
                    action,
                    subject,
                    description,
                    blocked_by,
                    write_scopes,
                    owner,
                    caller,
                },
                json,
            )?,
            TeamAction::Claim {
                id,
                expected_revision,
                caller,
                root,
                json,
            } => automation_cli::team_update(
                automation_cli::TeamUpdateArgs {
                    root,
                    id,
                    expected_revision,
                    action: "claim".into(),
                    subject: None,
                    description: None,
                    blocked_by: None,
                    write_scopes: None,
                    owner: None,
                    caller,
                },
                json,
            )?,
            TeamAction::Complete {
                id,
                expected_revision,
                caller,
                root,
                json,
            } => automation_cli::team_update(
                automation_cli::TeamUpdateArgs {
                    root,
                    id,
                    expected_revision,
                    action: "complete".into(),
                    subject: None,
                    description: None,
                    blocked_by: None,
                    write_scopes: None,
                    owner: None,
                    caller,
                },
                json,
            )?,
            TeamAction::Release {
                id,
                expected_revision,
                caller,
                root,
                json,
            } => automation_cli::team_update(
                automation_cli::TeamUpdateArgs {
                    root,
                    id,
                    expected_revision,
                    action: "release".into(),
                    subject: None,
                    description: None,
                    blocked_by: None,
                    write_scopes: None,
                    owner: None,
                    caller,
                },
                json,
            )?,
            TeamAction::Reopen {
                id,
                expected_revision,
                caller,
                root,
                json,
            } => automation_cli::team_update(
                automation_cli::TeamUpdateArgs {
                    root,
                    id,
                    expected_revision,
                    action: "reopen".into(),
                    subject: None,
                    description: None,
                    blocked_by: None,
                    write_scopes: None,
                    owner: None,
                    caller,
                },
                json,
            )?,
            TeamAction::Delete {
                id,
                expected_revision,
                caller,
                root,
                json,
            } => automation_cli::team_update(
                automation_cli::TeamUpdateArgs {
                    root,
                    id,
                    expected_revision,
                    action: "delete".into(),
                    subject: None,
                    description: None,
                    blocked_by: None,
                    write_scopes: None,
                    owner: None,
                    caller,
                },
                json,
            )?,
        },
        Command::Workflow { action } => match action {
            WorkflowAction::List { json } => automation_cli::workflow_list(json)?,
            WorkflowAction::Show { name, json } => automation_cli::workflow_show(&name, json)?,
            WorkflowAction::Save { file, json } => automation_cli::workflow_save(&file, json)?,
            WorkflowAction::Delete { name, json } => automation_cli::workflow_delete(&name, json)?,
            WorkflowAction::Run {
                name,
                args,
                session,
                json,
            } => automation_cli::workflow_run(&name, &args, session.as_deref(), json)?,
            WorkflowAction::Runs { id, json } => {
                automation_cli::workflow_runs(id.as_deref(), json)?
            }
            WorkflowAction::Ralph {
                objective,
                max_rounds,
                session,
                provider,
                json,
            } => automation_cli::ralph_run(
                &objective,
                max_rounds,
                session.as_deref(),
                &provider,
                json,
            )?,
        },
        Command::Webhook { action } => match action {
            WebhookCliAction::List { json } => {
                automation_cli::webhook_list(json)?;
                // v3.2: the same command also lists outbound endpoints from
                // webhooks.json (the local-first outbound webhook dispatcher).
                if !json {
                    eco::webhook_list()?;
                }
            }
            WebhookCliAction::Create {
                name,
                secret,
                event_filter,
                action,
                title,
                prompt,
                session,
                workflow,
                objective,
                max_rounds,
                message,
                json,
            } => automation_cli::webhook_create(
                automation_cli::WebhookCreateArgs {
                    name,
                    secret,
                    event_filter,
                    action,
                    title,
                    prompt,
                    session,
                    workflow,
                    objective,
                    max_rounds,
                    message,
                },
                json,
            )?,
            WebhookCliAction::Edit {
                id,
                name,
                secret,
                clear_secret,
                event_filter,
                clear_event,
                enable,
                disable,
                json,
            } => {
                let sec = if clear_secret {
                    Some(None)
                } else {
                    secret.map(Some)
                };
                let ef = if clear_event {
                    Some(None)
                } else {
                    event_filter.map(Some)
                };
                let enabled = if enable {
                    Some(true)
                } else if disable {
                    Some(false)
                } else {
                    None
                };
                automation_cli::webhook_edit(&id, name, sec, ef, enabled, json)?
            }
            WebhookCliAction::Delete { id, json } => automation_cli::webhook_delete(&id, json)?,
            WebhookCliAction::Test {
                id,
                endpoint,
                event,
                message,
                json,
            } => {
                if let Some(ep) = endpoint.as_deref() {
                    eco::webhook_test(Some(ep), &event, &message)?;
                } else if let Some(rule_id) = id.as_deref() {
                    automation_cli::webhook_test(rule_id, json)?;
                } else {
                    eco::webhook_test(None, &event, &message)?;
                }
            }
            WebhookCliAction::Trigger {
                id,
                event,
                body,
                signature,
                json,
            } => automation_cli::webhook_trigger(
                &id,
                event.as_deref(),
                &body,
                signature.as_deref(),
                json,
            )?,
            WebhookCliAction::Notifications { unread, json } => {
                automation_cli::webhook_notifications(unread, json)?
            }
            WebhookCliAction::Read { id, all, json } => {
                automation_cli::webhook_read(id.as_deref(), all, json)?
            }
        },
        Command::Automation { action, json } => match action {
            None => automation_cli::automation_overview(json)?,
            Some(AutomationAction::Schedules {
                active,
                inactive,
                limit,
                offset,
                json,
            }) => automation_cli::schedule_list(active, inactive, limit, offset, json)?,
            Some(AutomationAction::Goals { session, json }) => {
                automation_cli::goal_show(session.as_deref(), json)?
            }
            Some(AutomationAction::Team {
                root,
                status,
                owner,
                ready,
                json,
            }) => automation_cli::team_list(
                root.as_deref(),
                status.as_deref(),
                owner.as_deref(),
                if ready { Some(true) } else { None },
                json,
            )?,
            Some(AutomationAction::Workflows { json }) => automation_cli::workflow_list(json)?,
            Some(AutomationAction::Webhooks { json }) => automation_cli::webhook_list(json)?,
        },
        Command::Serve {
            host,
            port,
            token_file,
            state_dir,
            cwd,
            provider,
            model,
            wire,
            base_url,
            sandbox,
        } => {
            let sandbox = match sandbox {
                Some(s) => Some(parse_sandbox_flag(&s)?),
                None => None,
            };
            close_cli::serve_cmd::run(close_cli::serve_cmd::ServeConfig {
                host,
                port,
                token_file,
                state_dir,
                cwd,
                provider,
                model,
                wire,
                base_url,
                sandbox,
            })?
        }
        Command::Sdk => close_cli::sdk_server::run()?,
        Command::Acp {
            provider,
            model,
            cwd,
        } => {
            let cwd = match cwd {
                Some(c) => {
                    let p =
                        std::fs::canonicalize(&c).map_err(|e| anyhow::anyhow!("--cwd {c}: {e}"))?;
                    p.to_string_lossy().to_string()
                }
                None => std::env::current_dir()?.to_string_lossy().to_string(),
            };
            close_cli::acp_server::run(close_cli::acp_server::AcpDefaults {
                provider,
                model: model.unwrap_or_default(),
                cwd,
            })?
        }
        Command::Web {
            host,
            port,
            no_open,
            public_url,
            trusted_hosts,
            tls_cert,
            tls_key,
        } => cmd_web(
            host,
            port,
            no_open,
            public_url,
            trusted_hosts,
            tls_cert,
            tls_key,
        )?,
        Command::Auth { action } => cmd_auth(action)?,
        Command::Lang { action } => lang_cmd::cmd_lang(action)?,
        Command::Doctor { json } => doctor::run(json)?,
        Command::Completions { shell } => {
            print!("{}", completions::render(&shell)?);
        }
    }
    Ok(())
}

/// Resolve the installed `.app` bundle. The shim (`scripts/close-launcher.sh`)
/// only resolves it to find the CLI binary, so this is the order that matters
/// for `close app`: `$CLOSE_APP_PATH` → `install.json` beside the CLI binary →
/// the bundle this executable lives inside → the two conventional locations.
#[cfg_attr(not(target_os = "macos"), allow(dead_code))]
pub(super) fn resolve_app_bundle() -> Option<std::path::PathBuf> {
    let usable = |p: &std::path::Path| p.is_dir();

    if let Ok(explicit) = std::env::var("CLOSE_APP_PATH") {
        let p = std::path::PathBuf::from(explicit);
        if usable(&p) {
            return Some(p);
        }
    }

    // The desktop app writes ~/.config/close/launcher.json when it installs
    // the shim; honouring it here keeps `close app` working after the .app
    // is moved (the same order scripts/close-launcher.sh uses).
    let config = std::env::var_os("XDG_CONFIG_HOME")
        .filter(|v| !v.is_empty())
        .map(std::path::PathBuf::from)
        .or_else(|| {
            Some(close_core::paths::home_dir().join(".config"))
        });
    if let Some(config) = config {
        if let Ok(text) = std::fs::read_to_string(config.join("close").join("launcher.json")) {
            if let Ok(v) = serde_json::from_str::<serde_json::Value>(&text) {
                if let Some(app) = v.get("app").and_then(|s| s.as_str()) {
                    let p = std::path::PathBuf::from(app);
                    if usable(&p) {
                        return Some(p);
                    }
                }
            }
        }
    }

    if let Ok(exe) = std::env::current_exe() {
        if let Some(dir) = exe.parent() {
            // Written by build.sh next to the CLI binary.
            let sidecar = dir.join("install.json");
            if let Ok(text) = std::fs::read_to_string(&sidecar) {
                if let Ok(v) = serde_json::from_str::<serde_json::Value>(&text) {
                    if let Some(app) = v.get("app").and_then(|s| s.as_str()) {
                        let p = std::path::PathBuf::from(app);
                        if usable(&p) {
                            return Some(p);
                        }
                    }
                }
            }
            // <bundle>.app/Contents/Resources/close-cli/close → three levels up.
            // Survives a renamed or relocated bundle, and covers the dev tree.
            if let Some(app) = dir.ancestors().nth(3) {
                if app.extension().is_some_and(|e| e == "app") && usable(app) {
                    return Some(app.to_path_buf());
                }
            }
        }
    }

    let mut conventional = vec![std::path::PathBuf::from("/Applications/Close Agent.app")];
    conventional.push(close_core::paths::home_dir().join("Applications/Close Agent.app"));
    conventional.into_iter().find(|p| usable(p))
}

/// Non-macOS GUI front-end resolution (v5.3.1, B-09). The desktop shell is an
/// optional front end on Linux and Windows: `close app` looks for `close-app`
/// (or `close-app.exe`) in `$CLOSE_APP_BIN`, beside this executable, and on
/// PATH. Returns None when no front end is installed; the CLI/TUI never need it.
#[cfg(not(target_os = "macos"))]
pub(super) fn resolve_app_binary() -> Option<std::path::PathBuf> {
    let exe_name = if cfg!(windows) { "close-app.exe" } else { "close-app" };
    if let Ok(explicit) = std::env::var("CLOSE_APP_BIN") {
        let trimmed = explicit.trim();
        if !trimmed.is_empty() {
            let p = std::path::PathBuf::from(trimmed);
            if p.components().count() > 1 || p.is_absolute() {
                if p.is_file() {
                    return Some(p);
                }
            } else if let Some(found) = find_on_path(trimmed) {
                return Some(found);
            }
        }
    }
    if let Ok(exe) = std::env::current_exe() {
        if let Some(dir) = exe.parent() {
            for name in [exe_name, "close-app"] {
                let cand = dir.join(name);
                if cand.is_file() {
                    return Some(cand);
                }
            }
        }
    }
    find_on_path(exe_name)
}

#[cfg(not(target_os = "macos"))]
fn find_on_path(name: &str) -> Option<std::path::PathBuf> {
    let path = std::env::var_os("PATH")?;
    for dir in std::env::split_paths(&path) {
        let cand = dir.join(name);
        if cand.is_file() {
            return Some(cand);
        }
    }
    None
}

/// Platform dispatch used by `close app` and `close doctor`: a macOS `.app`
/// bundle on macOS, the `close-app` executable elsewhere.
pub(super) fn resolve_app() -> Option<std::path::PathBuf> {
    #[cfg(target_os = "macos")]
    {
        resolve_app_bundle()
    }
    #[cfg(not(target_os = "macos"))]
    {
        resolve_app_binary()
    }
}

/// `close app` / `close gui` — the one explicit way to start the GUI from a
/// terminal (docs/CLI-LAUNCH-PLAN.md §5). Typing a command must never open a
/// window; asking for the app must. The desktop shell is optional on Linux and
/// Windows: this launches it only when it is actually installed.
pub(super) fn cmd_app() -> anyhow::Result<()> {
    #[cfg(target_os = "macos")]
    {
        let Some(app) = resolve_app_bundle() else {
            let st = style::Style::detect();
            eprintln!(
                "close: {} app: Close Agent.app not found",
                st.paint(style::Color::Err, style::SYM_ERR)
            );
            eprint!(
                "{}",
                st.note("hint: install it to /Applications, or set CLOSE_APP_PATH=<path to .app>")
            );
            std::process::exit(1);
        };

        // LaunchServices activates a running instance instead of starting a
        // second one, which is the behaviour `close app` promises.
        let status = std::process::Command::new("open")
            .arg("-a")
            .arg(&app)
            .status()
            .map_err(|e| anyhow::anyhow!("open -a {}: {e}", app.display()))?;
        if !status.success() {
            anyhow::bail!("open -a {} exited with {status}", app.display());
        }
        Ok(())
    }

    #[cfg(not(target_os = "macos"))]
    {
        let Some(bin) = resolve_app_binary() else {
            let st = style::Style::detect();
            eprintln!(
                "close: {} app: close-app front end not found",
                st.paint(style::Color::Err, style::SYM_ERR)
            );
            eprint!(
                "{}",
                st.note("hint: install close-app on PATH or set CLOSE_APP_BIN=<path to close-app> (the GUI is optional; the CLI/TUI work without it)")
            );
            std::process::exit(1);
        };
        std::process::Command::new(&bin)
            .spawn()
            .map_err(|e| anyhow::anyhow!("start {}: {e}", bin.display()))?;
        Ok(())
    }
}

/// T1-5: export a session as structured, offline-replayable json/md.
pub(super) fn cmd_export(format: &str, session: &str) -> anyhow::Result<()> {
    let db = close_gui::db::Db::open()?;
    let bundle = close_gui::export::export_session(&db, session)?;
    println!("{}", close_gui::export::render(&bundle, format)?);
    Ok(())
}

/// T1-1: generate a plugin signing keypair on this machine (private key stays
/// outside the repository) and auto-trust its public key.
pub(super) fn plugin_keygen() -> anyhow::Result<()> {
    use close_plugins::sign;
    sign::keygen()?;
    let pubhex = std::fs::read_to_string(sign::public_key_path()).unwrap_or_default();
    println!("generated plugin signing keypair:");
    println!(
        "  private (SECRET, never commit): {}",
        sign::private_key_path().display()
    );
    println!(
        "  public                        : {}",
        sign::public_key_path().display()
    );
    println!(
        "  trusted                       : {}",
        sign::trusted_keys_dir().display()
    );
    println!("  public key (hex)              : {}", pubhex.trim());
    Ok(())
}

/// T1-1: sign a wasm plugin with the local private key.
pub(super) fn plugin_sign(path: &str) -> anyhow::Result<()> {
    use close_plugins::sign;
    let sig = sign::sign_file(std::path::Path::new(path))?;
    let sig_path = format!("{path}.sig");
    std::fs::write(&sig_path, &sig)?;
    println!("wrote {sig_path}");
    Ok(())
}

/// T1-1: install a wasm plugin — validates it, verifies its mandatory detached
/// signature against the trust list, then copies wasm + sig + blake3 hash.
pub(crate) fn plugin_add(path: &str) -> anyhow::Result<()> {
    use close_plugins::{sign, PluginManager};
    let src = std::path::Path::new(path);
    let bytes = std::fs::read(src).map_err(|e| anyhow::anyhow!("read {path}: {e}"))?;
    let dir = close_plugins::plugins_dir();
    let mgr = PluginManager::new(dir.clone())?;
    mgr.validate_wasm(&bytes)
        .map_err(|e| anyhow::anyhow!("not a valid wasm module: {e}"))?;

    // Mandatory detached signature.
    let sig_path = std::path::PathBuf::from(format!("{path}.sig"));
    let sig_hex = std::fs::read_to_string(&sig_path).map_err(|_| {
        anyhow::anyhow!(
            "missing signature {} — sign it first: `close plugin sign {path}`",
            sig_path.display()
        )
    })?;
    let keys = sign::load_trusted_keys();
    if let Err(e) = sign::verify_wasm(&bytes, sig_hex.trim(), &keys) {
        anyhow::bail!("signature verification FAILED for {path}: {e}");
    }

    std::fs::create_dir_all(&dir)?;
    let fname = src
        .file_name()
        .ok_or_else(|| anyhow::anyhow!("invalid file name"))?;
    let dst = dir.join(fname);
    // Write the bytes that were verified, not a fresh copy of the path: a
    // `copy` here re-read the source after the signature check, so replacing
    // the file between the two calls installed unverified code (CLI-022).
    std::fs::write(&dst, &bytes)?;
    let (id, _ver) = PluginManager::parse_filename(&fname.to_string_lossy());
    let hash = sign::blake3_hex(&bytes);
    std::fs::write(dir.join(format!("{id}.hash")), &hash)?;
    std::fs::copy(&sig_path, dir.join(format!("{id}.sig")))?;
    println!(
        "installed plugin '{id}' -> {} (signature verified; blake3 {hash})",
        dst.display()
    );
    Ok(())
}

/// v1.3.0: install a manifest plugin directory (copies files, runs nothing).
pub(crate) fn plugin_install_dir(path: &str) -> anyhow::Result<()> {
    let st = style::Style::detect();
    let src = std::path::PathBuf::from(path);
    if !src.is_dir() {
        anyhow::bail!("not a directory: {path}");
    }
    match close_core::plugin_manifest::install(&src) {
        Ok(m) => {
            println!(
                "{}",
                st.status(
                    style::SYM_OK,
                    style::Color::Ok,
                    &format!("installed plugin {} ({})", m.id, m.name)
                )
            );
            if !m.skills.is_empty() {
                println!("  skills: {}", m.skills.join(", "));
            }
            if !m.mcp.is_empty() {
                let ids: Vec<&str> = m.mcp.iter().map(|s| s.id.as_str()).collect();
                println!("  mcp: {}", ids.join(", "));
            }
            if !m.hooks.is_empty() {
                println!("  hooks: {}", m.hooks.len());
            }
            Ok(())
        }
        Err(e) => anyhow::bail!("plugin install failed: {e}"),
    }
}

pub(super) fn plugin_list_manifests() {
    let st = style::Style::detect();
    let list = close_core::plugin_manifest::installed();
    if list.is_empty() {
        return;
    }
    println!(
        "\n{}",
        st.head("manifest plugins", &format!("{} installed", list.len()))
    );
    for m in &list {
        let mut parts = Vec::new();
        if !m.skills.is_empty() {
            parts.push(format!("{} skill dir(s)", m.skills.len()));
        }
        if !m.mcp.is_empty() {
            parts.push(format!("{} mcp", m.mcp.len()));
        }
        if !m.hooks.is_empty() {
            parts.push(format!("{} hook(s)", m.hooks.len()));
        }
        println!("  {:<20} {:<10} {}", m.id, m.version, parts.join(" · "));
    }
}

pub(super) fn plugin_list() {
    use close_plugins::PluginManager;
    let dir = close_plugins::plugins_dir();
    let st = style::Style::detect();
    let mut rows: Vec<Vec<String>> = Vec::new();
    if let Ok(rd) = std::fs::read_dir(&dir) {
        for e in rd.flatten() {
            let p = e.path();
            if p.extension().and_then(|x| x.to_str()) == Some("wasm") {
                let (id, ver) = PluginManager::parse_filename(
                    &p.file_name().unwrap_or_default().to_string_lossy(),
                );
                let size = std::fs::metadata(&p).map(|m| m.len()).unwrap_or(0);
                rows.push(vec![
                    format!("{} {}", st.paint(style::Color::Ok, style::SYM_OK), id),
                    format!("v{ver}"),
                    style::thousands(size),
                ]);
            }
        }
    }
    println!(
        "{}",
        st.head("plugin list", &format!("{} installed", rows.len()))
    );
    if rows.is_empty() {
        print!(
            "{}",
            st.status(style::SYM_IDLE, style::Color::Dim, "no plugins installed")
        );
        println!();
        print!("{}", st.note(&format!("location: {}", tilde(&dir))));
        print!("{}", st.note("hint: close plugin add <path-to.wasm>"));
        return;
    }
    print!("{}", st.table(&["PLUGIN", "VERSION", "BYTES"], &rows, &[2]));
    println!();
    print!("{}", st.note(&format!("location: {}", tilde(&dir))));
}

pub(super) fn plugin_remove(id: &str) -> anyhow::Result<()> {
    use close_plugins::PluginManager;
    let dir = close_plugins::plugins_dir();
    // Exact id, not a prefix, and a real count: PluginManager maps every
    // installed artifact back to its plugin, so removing "foo" cannot touch
    // "foobar", an unknown id is an error, and a failed delete propagates
    // instead of being swallowed into "removed N" (CLI-001).
    let wasm_err = match PluginManager::remove_installed_files(&dir, id) {
        Ok(n) => {
            println!("removed {n} file(s) for '{id}'");
            let mut reg = close_plugins::ExtensionRegistry::load();
            if reg.remove(id).is_some() {
                let _ = reg.save();
            }
            return Ok(());
        }
        Err(e) => e,
    };
    // v3.2: manifest bundles live in the extension registry; uninstall them
    // through the same provenance-aware path the GUI uses.
    let mut reg = close_plugins::ExtensionRegistry::load();
    reg.scan_disk(&dir);
    if reg.get(id).is_some() {
        let rec = close_plugins::market::uninstall(id, &dir, &mut reg)
            .map_err(|e| anyhow::anyhow!("{e}"))?;
        reg.save()?;
        println!(
            "removed extension '{}' (v{}, {})",
            rec.id, rec.version, rec.kind
        );
        return Ok(());
    }
    Err(wasm_err)
}

pub(super) fn plugin_info(id: &str) -> anyhow::Result<()> {
    let dir = close_plugins::plugins_dir();
    let mut found = false;
    if let Ok(rd) = std::fs::read_dir(&dir) {
        for e in rd.flatten() {
            let name = e.file_name().to_string_lossy().to_string();
            // Same exact-id rule as plugin remove: a prefix would report
            // another plugin's module as if it were this one (CLI-001).
            let is_this_plugin = close_plugins::PluginManager::plugin_id_of_file(&name)
                .is_some_and(|p| p.as_str() == id);
            if is_this_plugin && name.ends_with(".wasm") {
                let bytes = std::fs::read(e.path())?;
                let hash = blake3::hash(&bytes).to_hex().to_string();
                println!(
                    "{}: {} bytes, blake3 {hash}",
                    e.path().display(),
                    bytes.len()
                );
                found = true;
            }
        }
    }
    if !found {
        anyhow::bail!("plugin '{id}' not found in {}", dir.display());
    }
    Ok(())
}

impl ProviderOverrides {
    pub(super) fn apply(&self, p: &mut close_core::config::ModelProfile) {
        if let Some(w) = &self.wire {
            p.wire_api = w.clone();
        }
        if let Some(b) = &self.base_url {
            p.base_url = b.clone();
        }
        if let Some(m) = &self.model {
            p.model = m.clone();
        }
    }
}

pub(super) fn synthetic_profile(
    name: &str,
    vendor: &str,
    base_url: &str,
    api_key: &str,
    model: &str,
    wire_api: &str,
    vision: bool,
    video: bool,
    audio: bool,
) -> close_core::config::ModelProfile {
    close_core::config::ModelProfile {
        name: name.to_string(),
        vendor: vendor.to_string(),
        base_url: base_url.to_string(),
        api_key: api_key.to_string(),
        api_key_ref: None,
        model: model.to_string(),
        vision,
        video,
        audio,
        reasoning: close_core::config::ReasoningMode::Auto,
        effort: close_core::config::ReasoningEffort::High,
        context_window: 0,
        thinking_wire: String::new(),
        wire_api: wire_api.to_string(),
        ..Default::default()
    }
}

/// Register the provider this run should use and return its registry id.
///
/// v1.0.117: this used to hardcode `OpenAIProvider` and ignore `wire_api`
/// entirely, so `--provider claude-sonnet-5 --wire anthropic` was impossible
/// and native-wire profiles could only be used from the GUI. Resolution now
/// goes through `providers::build_provider`, in this order:
///   explicit id (`[[profiles]]` then `[[providers]]`) → `[model]` →
///   first profile → first provider → mock.
pub(super) fn select_provider(
    cfg: &close_core::config::Config,
    providers: &Arc<close_core::provider::ProviderRegistry>,
    preferred_id: Option<&str>,
    ov: &ProviderOverrides,
) -> anyhow::Result<String> {
    use close_core::provider::MockProvider;
    use close_core::providers::build_provider_with;

    // v3.0.11: an explicit `--provider mock` is a request for the built-in
    // mock, not a synonym for "auto". Before this it was mapped to None, so a
    // configured [model]/[[profiles]] silently won and a mock run made real
    // network calls (and real charges).
    if preferred_id == Some("mock") {
        providers.register(MockProvider::new(
            "mock",
            "mock-model",
            "[Mock] No provider configured.",
        ));
        return Ok("mock".to_string());
    }

    let timeout = cfg.tools.timeout_secs.max(60) as u64;

    // 1. An explicit id wins. Before 1.0.117 a `[model]` section silently
    // shadowed it, so `--provider` looked like a no-op.
    if let Some(pid) = preferred_id {
        let mut prof = if let Some(p) = cfg.profiles.iter().find(|p| p.name == pid) {
            p.clone()
        } else if let Some(pc) = cfg.providers.iter().find(|p| p.id == pid) {
            let mut s = synthetic_profile(
                &pc.id,
                "custom",
                &pc.base_url,
                pc.api_key.as_deref().unwrap_or(""),
                &pc.model,
                &pc.wire_api,
                false,
                false,
                false,
            );
            s.api_key_ref = pc.api_key_ref.clone();
            s
        } else if pid == "user-model" && cfg.model.is_some() {
            let m = cfg.model.as_ref().unwrap();
            let mut s = synthetic_profile(
                "user-model",
                &m.provider,
                &m.base_url,
                &m.api_key,
                &m.model_name,
                &m.wire_api,
                m.vision_enabled,
                m.video_enabled,
                m.audio_enabled,
            );
            s.api_key_ref = m.api_key_ref.clone();
            s
        } else {
            anyhow::bail!("provider '{pid}' not found (checked [[profiles]] and [[providers]])");
        };
        let mut max_retries = 3;
        if let Some(pc) = cfg.providers.iter().find(|p| p.id == pid) {
            max_retries = pc.max_retries;
        } else if pid == "user-model" {
            if let Some(m) = cfg.model.as_ref() {
                max_retries = m.max_retries;
            }
        }
        let thinking_wire = if pid == "user-model" {
            match cfg.model.as_ref() {
                Some(m) => cfg.thinking_wire_for_legacy(&m.provider, &m.base_url, &m.model_name),
                None => String::new(),
            }
        } else {
            cfg.thinking_wire_for_profile(&prof)
        };
        ov.apply(&mut prof);
        let built = build_provider_with(
            Some(cfg),
            &prof,
            pid.to_string(),
            timeout,
            max_retries,
            None,
            true,
            &thinking_wire,
        )?;
        providers.register_boxed(built);
        return Ok(pid.to_string());
    }

    // 1.5 v4.0.4: the active profile wins over the legacy `[model]` section,
    // the same precedence the GUI/TUI use (Settings stores the chosen model in
    // [[profiles]] + [model].active_profile and does not rewrite [model]).
    if let Some(profile) = cfg.active_profile_ref() {
        let mut prof = profile.clone();
        ov.apply(&mut prof);
        let id = prof.name.clone();
        let thinking_wire = cfg.thinking_wire_for_profile(&prof);
        let built = build_provider_with(
            Some(cfg),
            &prof,
            id.clone(),
            timeout,
            3,
            None,
            true,
            &thinking_wire,
        )?;
        providers.register_boxed(built);
        return Ok(id);
    }

    // 2. The legacy `[model]` section.
    if let Some(m) = &cfg.model {
        let mut prof = synthetic_profile(
            "user-model",
            &m.provider,
            &m.base_url,
            &m.api_key,
            &m.model_name,
            &m.wire_api,
            m.vision_enabled,
            m.video_enabled,
            m.audio_enabled,
        );
        prof.api_key_ref = m.api_key_ref.clone();
        ov.apply(&mut prof);
        let thinking_wire = cfg.thinking_wire_for_legacy(&m.provider, &m.base_url, &m.model_name);
        let built = build_provider_with(
            Some(cfg),
            &prof,
            "user-model".to_string(),
            timeout,
            m.max_retries,
            None,
            true,
            &thinking_wire,
        )?;
        providers.register_boxed(built);
        return Ok("user-model".to_string());
    }

    // 3. First named profile, then first legacy provider.
    if let Some(p) = cfg.profiles.first() {
        let mut prof = p.clone();
        ov.apply(&mut prof);
        let id = prof.name.clone();
        let thinking_wire = cfg.thinking_wire_for_profile(&prof);
        let built = build_provider_with(
            Some(cfg),
            &prof,
            id.clone(),
            timeout,
            3,
            None,
            true,
            &thinking_wire,
        )?;
        providers.register_boxed(built);
        return Ok(id);
    }
    if let Some(pc) = cfg.providers.first() {
        let mut prof = synthetic_profile(
            &pc.id,
            "custom",
            &pc.base_url,
            pc.api_key.as_deref().unwrap_or(""),
            &pc.model,
            &pc.wire_api,
            false,
            false,
            false,
        );
        prof.api_key_ref = pc.api_key_ref.clone();
        ov.apply(&mut prof);
        let id = prof.name.clone();
        let thinking_wire = cfg.thinking_wire_for_profile(&prof);
        let built = build_provider_with(
            Some(cfg),
            &prof,
            id.clone(),
            timeout,
            pc.max_retries,
            None,
            true,
            &thinking_wire,
        )?;
        providers.register_boxed(built);
        return Ok(id);
    }

    providers.register(MockProvider::new(
        "mock",
        "mock-model",
        "[Mock] No provider configured.",
    ));
    Ok("mock".to_string())
}

/// Load config: user-level (~/.close-code/config.toml) -> project-level (close.toml) -> exe dir -> defaults.
/// `load_auto` already falls back in this order internally (see the load_auto comment in close-core/src/config.rs).
pub(super) fn load_config() -> close_core::config::Config {
    close_core::config::Config::load_auto()
}

/// Startup check: print a friendly hint when no provider is available
pub(super) fn ensure_configured(cfg: &close_core::config::Config) -> anyhow::Result<()> {
    if cfg.has_usable_provider() {
        return Ok(());
    }
    // docs/CLI-STYLE.md §7: three lines — what happened, where, the next
    // command — and §6 routes "nothing configured" to exit 3.
    let st = style::Style::detect();
    eprintln!(
        "{} {}",
        st.paint(style::Color::Err, style::SYM_ERR),
        st.bold("close: no usable model provider")
    );
    // Both continuation lines go through `note`, which wraps at the terminal
    // width. The hint is 95 columns spelled out — hand-wrapped it would spill
    // out of a 40-column window, which is the same defect the table widths had.
    eprint!(
        "{}",
        st.note("config: ~/.close-code/config.toml (0 usable providers)")
    );
    eprint!(
        "{}",
        st.note("hint: close models add --name work --model gpt-4o --base-url https://api.openai.com/v1")
    );
    std::process::exit(3);
}

pub(super) fn run_agent(
    task: &str,
    preferred_provider: Option<&str>,
    steps: usize,
    reasoning: bool,
    trace: bool,
    ov: &ProviderOverrides,
    resume: Option<&str>,
) -> anyhow::Result<close_core::agent::AgentOutcome> {
    let dir = std::env::current_dir()?;
    run_agent_in(
        &dir,
        task,
        steps,
        reasoning,
        preferred_provider,
        trace,
        None,
        ov,
        resume,
    )
}

/// v1.0.117 (M6): the same loop, with an explicit working directory so the eval
/// runner can point it at a throwaway fixture crate.
pub(crate) fn run_agent_in(
    dir: &std::path::Path,
    task: &str,
    steps: usize,
    reasoning: bool,
    preferred_provider: Option<&str>,
    trace: bool,
    temperature: Option<f64>,
    ov: &ProviderOverrides,
    resume: Option<&str>,
) -> anyhow::Result<close_core::agent::AgentOutcome> {
    use close_core::agent::{Agent, AgentConfig};
    use close_core::provider::ProviderRegistry;

    if task.trim().is_empty() {
        anyhow::bail!("empty message: refusing to start a turn with no text");
    }
    let cfg = load_config();
    // v3.1.2: opt this turn into the project-memory prompt digest.
    let _ = close_core::memory_store::activate_for_thread();
    // v1.0.117 (M4) / v4.0.4: configure the sandbox tier, writable roots,
    // approval policy and the process-wide tool concurrency/timeout ceilings.
    cfg.tools.apply_process_runtime();
    let providers = Arc::new(ProviderRegistry::new());
    let provider_id = select_provider(&cfg, &providers, preferred_provider, ov)?;

    // v3.1.1 (G07): CLI == GUI. The terminal registers the SAME shared tool
    // surface as the desktop runtime (including bg_* and recall), over the
    // same SQLite store, and names the conversation this turn belongs to so
    // recall/close_*/bg_* resolve it exactly like a GUI turn.
    let state = close_cli::shared::open_headless_state()?;
    let resolved_resume = match resume {
        Some(s) => Some(crate::parity::resolve_session(state.db.as_ref(), s)?),
        None => None,
    };
    let turn_session = resolved_resume
        .clone()
        .unwrap_or_else(|| uuid::Uuid::new_v4().to_string());
    state.set_active_session(turn_session.clone());
    close_gui::close_ops::set_turn_session(&turn_session);
    close_core::automation::set_current_session(&turn_session);
    let tools = close_cli::shared::build_registry(state.clone(), providers.clone());

    // v4.0.4: map every Config-owned runtime field through the shared
    // mapper (max_tokens, temperature, reasoning/effort, media caps, autonomy /
    // trust / paranoid, intercept / judge policy, context thresholds,
    // max_turn_secs, max_parallel_tool_calls, retry policy, wire/window).
    let mut ac = AgentConfig::default();
    ac.apply_config(&cfg);
    // A configured [model].max_steps is honored verbatim (same value the GUI
    // and TUI use); unset keeps the CLI's step budget.
    ac.max_steps = match cfg.model.as_ref().and_then(|m| m.max_steps) {
        Some(n) => n as usize,
        None => steps.max(1),
    };
    ac.cwd = dir.to_string_lossy().to_string();
    ac.temperature = temperature.or(ac.temperature);
    ac.provider_id = provider_id;
    // v1.1.13: the journal only opens for a non-empty task id, and its
    // manifest is what `close changes` / `close undo` read. Left empty, a
    // turn that really wrote a file left no record of it.
    ac.task_id = uuid::Uuid::new_v4().to_string();
    if reasoning {
        ac.reasoning = true;
    }
    let agent = Agent::new(providers, tools, ac)
        .with_compaction_engine(std::sync::Arc::new(cfg.compaction_engine()));
    // v1.1.22: CLI == GUI. The advisor is resolved from the same config table,
    // so a terminal turn gets the same second opinion the app does.
    let advisor = close_core::advisor::from_config(
        &cfg,
        cfg.model
            .as_ref()
            .and_then(|m| m.active_profile.clone())
            .unwrap_or_default()
            .as_str(),
    );
    let mut agent = agent.with_advisor_opt(advisor);
    match resume {
        // `close ask --session <id>` is the app's "open this conversation and
        // keep typing": the stored messages become the model's context, and the
        // new turn is written back so the sidebar shows one thread.
        Some(_session) => {
            // ── v3.0.6 (D-02): the turn is DURABLE BEFORE AND DURING the run ──
            //
            // 3.0.5 ran the whole turn first and then wrote `user` + `assistant`
            // in one go. Everything the turn produced — the user's own message,
            // every tool result, the partially generated answer — lived only in
            // this process's memory until `run_continued` returned Ok. A Ctrl-C,
            // a cancelled turn or a kill therefore left the conversation with
            // ZERO messages, which is exactly what the bench's `interrupt` and
            // `interrupt-history` scenarios measured, and why a stopped turn was
            // unrecoverable in the terminal while the app kept the same turn.
            //
            // The order now matches the app's (state.rs: push_history_tool_start
            // before a call, finish_history_tool after it; runtime.rs: the user
            // row before the request; one assistant row for the answer), so the
            // two front ends no longer disagree about what survives a Stop.
            let db = state.db.clone();
            // Resolved once above (prefix rule included) and reused so the
            // shared tool session and the history session are the same id.
            let session = resolved_resume.clone().ok_or_else(|| {
                anyhow::anyhow!("--session was not resolved before the turn started")
            })?;
            let stored = db.list_messages(&session)?;
            let sys = AgentConfig::default().system_prompt.clone();
            let mut history = vec![close_core::provider::ChatMessage::system(&sys)];
            history.extend(crate::parity::history_from(&stored));
            let history_len = history.len();

            // The user's message is durable the moment it is accepted, before
            // any model call. `history` was read BEFORE this insert on purpose:
            // the loop appends the task itself, and replaying it here would send
            // it twice.
            let opened = crate::parity::now_iso();
            // v3.2: open the turn in the append-only session log first.
            let _ = db.begin_turn(&session, &opened);
            db.add_message(&session, "user", task, None, &opened)?;
            db.touch_session(&session, &opened)?;
            // v3.2: fail-closed write-ahead checkpoints before every model
            // request and every tool body (same contract as the GUI runtime).
            {
                let db_req = db.clone();
                let session_req = session.clone();
                let db_tool = db.clone();
                let session_tool = session.clone();
                agent = agent
                    .with_before_request(move |step: u32| -> anyhow::Result<()> {
                        let ts = crate::parity::now_iso();
                        db_req
                            .checkpoint_before_request(&session_req, step as u64, None, &ts)
                            .map_err(|e| anyhow::anyhow!("session checkpoint failed: {e}"))
                    })
                    .with_before_tool(
                        move |call_id: &str, name: &str, args: &str| -> anyhow::Result<()> {
                            let ts = crate::parity::now_iso();
                            db_tool
                                .checkpoint_before_tool(&session_tool, call_id, name, args, &ts)
                                .map_err(|e| anyhow::anyhow!("tool checkpoint failed: {e}"))
                        },
                    );
            }

            // One tool row per call: created before the call runs, filled in
            // when it reports back (db.rs update_tool_message). A row still
            // saying "running" when the turn ends is closed below, so a replayed
            // transcript never shows a spinner that can never resolve.
            type RowIds = parking_lot::Mutex<std::collections::HashMap<String, i64>>;
            let rows: std::sync::Arc<RowIds> =
                std::sync::Arc::new(parking_lot::Mutex::new(std::collections::HashMap::new()));
            {
                let db = db.clone();
                let session = session.clone();
                let rows = rows.clone();
                agent = agent.with_tool_start(move |call_id, name, args| {
                    let meta = serde_json::json!([{
                        "name": name,
                        "status": "running",
                        "call_id": call_id,
                        "args": args,
                    }]);
                    let ts = crate::parity::now_iso();
                    if let Ok(id) = db.add_message(
                        &session,
                        "tool",
                        &format!("{name} running"),
                        Some(&meta),
                        &ts,
                    ) {
                        rows.lock().insert(call_id.to_string(), id);
                    }
                });
            }
            {
                let db = db.clone();
                let session = session.clone();
                let rows = rows.clone();
                agent = agent.with_tool_trace(move |call_id, name, args, status, ms, out| {
                    // v3.1.1: a failed call persists its bounded error text so a
                    // GUI replay of this CLI session shows the failure advice /
                    // reason the same way the live terminal row does.
                    let shown = tool_row_result(out);
                    let err = if status == "ok" {
                        serde_json::Value::Null
                    } else {
                        serde_json::Value::String(shown.clone())
                    };
                    let meta = serde_json::json!([{
                        "name": name,
                        "status": status,
                        "call_id": call_id,
                        "args": args,
                        "result": shown,
                        "error": err,
                    }]);
                    let content = format!("{name} {status}");
                    match rows.lock().remove(call_id) {
                        // The row the start hook created. Updating in place is
                        // what keeps the transcript in call order.
                        Some(id) if id > 0 => {
                            let _ = db.update_tool_message(id, &content, Some(&meta));
                        }
                        // The start hook lost the insert: append the finished row
                        // anyway, because a tool result must never be silently
                        // missing from the record.
                        _ => {
                            let ts = crate::parity::now_iso();
                            let _ = db.add_message(&session, "tool", &content, Some(&meta), &ts);
                        }
                    }
                    if trace {
                        print_tool_trace(name, args, status, ms, out);
                    }
                });
            }

            // Ctrl-C must end the turn, not delete it. With the default SIGINT
            // disposition the process died where it stood: no tail write, no row
            // finalisation, and the tool that was in flight stayed "running"
            // for good. The first press is now the same cooperative cancel the
            // loop already understands (AgentOutcome::cancelled); a second press
            // exits, because a terminal must always be recoverable.
            let cancel = std::sync::Arc::new(std::sync::atomic::AtomicBool::new(false));
            agent = agent.with_cancel(cancel.clone());
            let _interrupts = install_interrupt_cancel(cancel);

            let result = agent.run_continued(history, task);
            // Whatever happened — cancel, provider error, a plain Err — every row
            // this turn opened is closed before anything else is reported.
            let _ = db.finalize_running_tool_rows(&session, "cancelled");
            let reason = match &result {
                Ok(o) if o.cancelled => "cancelled",
                Ok(_) => "completed",
                Err(_) => "failed",
            };
            let usage = match &result {
                Ok(o) => Some(serde_json::json!({
                    "prompt_tokens": o.total_prompt_tokens,
                    "completion_tokens": o.total_completion_tokens,
                    "cache_read_tokens": o.total_cache_read_tokens,
                    "cache_creation_tokens": o.total_cache_creation_tokens,
                    "model_calls": o.model_calls,
                })),
                Err(_) => None,
            };
            let outcome = match result {
                Ok(outcome) => {
                    let ts = crate::parity::now_iso();
                    let answer = assistant_row_text(&outcome);
                    db.add_message(&session, "assistant", &answer, None, &ts)?;
                    db.touch_session(&session, &ts)?;
                    if trace {
                        let now = db.list_messages(&session).map(|r| r.len()).unwrap_or(0);
                        eprintln!(
                            "[resume] session={} history={} -> messages now {}",
                            session.chars().take(8).collect::<String>(),
                            history_len,
                            now
                        );
                    }
                    let _ = db.end_turn(&session, reason, usage, &crate::parity::now_iso());
                    outcome
                }
                Err(e) => {
                    let _ = db.end_turn(&session, reason, usage, &crate::parity::now_iso());
                    return Err(e);
                }
            };
            Ok(outcome)
        }
        None => {
            if trace {
                // v1.0.117: one line per tool call. The M3 acceptance is "the
                // correct file is touched within 3 steps", which cannot be
                // answered from a step COUNT alone — the arguments and the
                // result are what show the first hit.
                agent = agent.with_tool_trace(|_id, name, args, status, ms, out| {
                    print_tool_trace(name, args, status, ms, out);
                });
            }
            Ok(agent.run(task)?)
        }
    }
}

// === Interrupt-safe durable turns (v3.0.6 D-02) ===

/// One `--trace` line per tool call.
///
/// Three lines of output, not one: a grep result puts its hit paths on the
/// lines AFTER the "N match(es)" header, and the M3 acceptance asks which step
/// first TOUCHED the file.
pub(super) fn print_tool_trace(name: &str, args: &str, status: &str, ms: u64, out: &str) {
    let head: String = out.lines().take(3).collect::<Vec<_>>().join(" | ");
    let head: String = head.chars().take(240).collect();
    let st = style::Style::detect();
    let (sym, colour) = if status == "ok" {
        (style::SYM_OK, style::Color::Ok)
    } else {
        (style::SYM_ERR, style::Color::Err)
    };
    eprintln!(
        "[tool] {name} {} {ms}ms args={} head={}",
        st.paint(colour, &format!("{sym} {status}")),
        args.chars().take(200).collect::<String>(),
        head.replace('\n', " ")
    );
}

/// The part of a tool's output that goes into its transcript row.
///
/// The row is an execution record, not the wire: an unbroken `cargo test`
/// traceback would bloat the database and the sidebar alike. Keeping the head
/// preserves what a human reads, and the note makes the cut visible instead of
/// pretending the output ended there.
pub(super) fn tool_row_result(out: &str) -> String {
    const KEEP: usize = 4000;
    let total = out.chars().count();
    if total <= KEEP {
        return out.to_string();
    }
    let head: String = out.chars().take(KEEP).collect();
    format!(
        "{head}\n[... truncated for the transcript: {} more character(s)]",
        total - KEEP
    )
}

/// What goes into the `assistant` row for a finished turn.
///
/// A cancelled turn produced a PARTIAL answer. Storing it verbatim would put
/// half a message in the transcript as if it were the model's finished
/// say-so, so the row says out loud that the turn was stopped.
pub(super) fn assistant_row_text(outcome: &close_core::agent::AgentOutcome) -> String {
    const STOPPED: &str = "[interrupted before the turn finished]";
    let answer = outcome.answer.trim_end();
    if !outcome.cancelled {
        return answer.to_string();
    }
    if answer.is_empty() {
        STOPPED.to_string()
    } else {
        format!("{answer}\n\n{STOPPED}")
    }
}

/// Async-signal-safe: one atomic increment and nothing else.
#[cfg(unix)]
pub(super) extern "C" fn note_sigint(_: libc::c_int) {
    SIGINT_PRESSES.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
}

impl Drop for InterruptGuard {
    fn drop(&mut self) {
        self.stop.store(true, std::sync::atomic::Ordering::Relaxed);
        if let Some(watcher) = self.watcher.take() {
            let _ = watcher.join();
        }
        #[cfg(unix)]
        {
            let previous = SIGINT_PREVIOUS.lock().ok().and_then(|p| *p);
            if let Some(previous) = previous {
                unsafe {
                    libc::signal(libc::SIGINT, previous);
                }
            }
        }
        SIGINT_PRESSES.store(0, std::sync::atomic::Ordering::SeqCst);
    }
}

/// Turn Ctrl-C into a cooperative cancel for the turn in flight.
///
/// The loop already knows how to stop on its own cancel flag and still return
/// an outcome (AgentOutcome::cancelled), which is what lets the turn's tail be
/// persisted instead of vanishing with the process.
#[cfg(unix)]
pub(super) fn install_interrupt_cancel(
    cancel: Arc<std::sync::atomic::AtomicBool>,
) -> InterruptGuard {
    use std::sync::atomic::Ordering;
    SIGINT_PRESSES.store(0, Ordering::SeqCst);
    let previous =
        unsafe { libc::signal(libc::SIGINT, note_sigint as *const () as libc::sighandler_t) };
    if let Ok(mut slot) = SIGINT_PREVIOUS.lock() {
        *slot = Some(previous);
    }
    let stop = Arc::new(std::sync::atomic::AtomicBool::new(false));
    let flag = stop.clone();
    let watcher = std::thread::spawn(move || {
        while !flag.load(Ordering::Relaxed) {
            match SIGINT_PRESSES.load(Ordering::SeqCst) {
                // The user pressed Stop: the loop honours this flag at its next
                // step boundary and the tail of the turn is still written.
                0 => {}
                1 => cancel.store(true, Ordering::SeqCst),
                // Pressed twice: "give me my terminal back now".
                _ => std::process::exit(130),
            }
            std::thread::sleep(std::time::Duration::from_millis(20));
        }
    });
    InterruptGuard {
        stop,
        watcher: Some(watcher),
    }
}

/// No SIGINT disposition to change on this platform; Ctrl-C keeps whatever the
/// host gives it. The turn is still durable, so the rows written before the
/// interrupt survive either way.
#[cfg(not(unix))]
pub(super) fn install_interrupt_cancel(
    _cancel: Arc<std::sync::atomic::AtomicBool>,
) -> InterruptGuard {
    InterruptGuard {
        stop: Arc::new(std::sync::atomic::AtomicBool::new(false)),
        watcher: None,
    }
}

// === Subcommand implementations ===

pub(super) fn self_test() -> anyhow::Result<()> {
    let start = std::time::Instant::now();
    let runtime = close_runtime::bootstrap_default()?;
    let health = runtime.health();
    let st = style::Style::detect();

    println!("{}", st.head("self-test", "runtime"));
    print!(
        "{}",
        st.kv_block(&[
            ("kernel tasks", style::thousands(health.kernel_tasks as u64)),
            ("plugins", style::thousands(health.plugins as u64)),
            ("boot", format!("{} ms", health.boot_elapsed_ms)),
            ("uptime", format!("{} ms", health.uptime_ms)),
        ])
    );

    let bus = close_core::event::EventBus::new();
    let rx = bus.subscribe("test.echo");
    bus.publish(&close_core::event::Event::new(
        "test.echo",
        b"pong".to_vec(),
        "self-test",
    ));
    let got = rx.try_recv()?;
    println!();
    print!(
        "{}",
        st.status(
            style::SYM_OK,
            style::Color::Ok,
            &format!(
                "event bus  payload={:?}",
                String::from_utf8_lossy(&got.payload)
            )
        )
    );
    println!();
    print!(
        "{}",
        st.note(&format!("total {} ms", start.elapsed().as_millis()))
    );
    Ok(())
}
