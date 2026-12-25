use super::*;

impl Risk {
    /// Lowercase name of the tier, for approval text and logs.
    pub fn as_str(self) -> &'static str {
        match self {
            Risk::ReadOnly => "read_only",
            Risk::Mutating => "mutating",
            Risk::NetworkOrExec => "network_or_exec",
            Risk::Destructive => "destructive",
        }
    }

    /// Classify one simple command from its program and arguments.
    ///
    /// The mapping is coarse on purpose: it answers "which approval tier does
    /// this need", not "what will this command touch". An unknown program is
    /// NetworkOrExec -- a binary the policy has never heard of may run anything,
    /// so it must never be treated as harmless.
    ///
    /// Redirections are folded in by the caller: a reader classified ReadOnly
    /// still truncates a file with '>'.
    pub fn classify(program: &str, args: &[String]) -> Risk {
        let name = basename(program);
        if name.is_empty() {
            return Risk::ReadOnly;
        }
        match name {
            other if other.starts_with("mkfs") => Risk::Destructive,
            "rm" | "rmdir" | "unlink" | "dd" | "shred" | "truncate" | "wipefs" | "kill"
            | "pkill" | "killall" | "shutdown" | "reboot" | "halt" | "poweroff" => {
                Risk::Destructive
            }
            "git" => match subcommand(args) {
                Some(
                    "status" | "log" | "diff" | "show" | "branch" | "rev-parse" | "describe"
                    | "blame" | "ls-files" | "show-ref" | "tag" | "remote",
                ) => Risk::ReadOnly,
                Some("clean") => Risk::Destructive,
                Some("reset") if args.iter().any(|arg| arg == "--hard") => Risk::Destructive,
                Some("push" | "pull" | "fetch" | "clone" | "submodule") => Risk::NetworkOrExec,
                _ => Risk::Mutating,
            },
            "cargo" => match subcommand(args) {
                Some("publish" | "install" | "add" | "remove" | "search" | "login") => {
                    Risk::NetworkOrExec
                }
                _ => Risk::Mutating,
            },
            "pip" | "pip3" => match subcommand(args) {
                Some("list" | "show" | "freeze" | "check") => Risk::ReadOnly,
                Some("install" | "download" | "uninstall" | "wheel") => Risk::NetworkOrExec,
                _ => Risk::Mutating,
            },
            "npm" | "pnpm" | "yarn" | "bun" => Risk::NetworkOrExec,
            "curl" | "wget" | "nc" | "ncat" | "netcat" | "ssh" | "scp" | "sftp" | "rsync"
            | "ftp" | "telnet" | "aria2c" => Risk::NetworkOrExec,
            "sh" | "bash" | "zsh" | "dash" | "fish" | "ksh" | "python" | "python3" | "node"
            | "ruby" | "perl" | "php" | "lua" | "deno" | "xargs" | "make" | "cmake" | "docker"
            | "podman" | "kubectl" | "terraform" | "ansible" | "helm" | "aws" | "gcloud" | "az" => {
                Risk::NetworkOrExec
            }
            "find" => {
                if args.iter().any(|arg| arg == "-delete") {
                    Risk::Destructive
                } else if args
                    .iter()
                    .any(|arg| arg == "-exec" || arg == "-execdir" || arg == "-ok")
                {
                    Risk::NetworkOrExec
                } else {
                    Risk::ReadOnly
                }
            }
            // v3.1.1 (P1-14 sibling): a sed script with w/W/e (or s///w, s///e,
            // any delimiter, or an opaque -f file) writes files or executes
            // commands — it is not a ReadOnly program. Same walker as the
            // safety table, so the risk tier and the read-only verdict agree.
            "sed" if crate::safety::sed_args_write_or_exec(args) => Risk::NetworkOrExec,
            "sed" if crate::safety::sed_in_place(args.iter().map(String::as_str)) => Risk::Mutating,
            "sed" | "awk" | "ls" | "cat" | "head" | "tail" | "less" | "more" | "wc" | "grep"
            | "rg" | "ag" | "sort" | "uniq" | "cut" | "tr" | "jq" | "pwd" | "echo" | "printf"
            | "which" | "whereis" | "id" | "whoami" | "date" | "uname" | "du" | "df" | "file"
            | "stat" | "tree" | "basename" | "dirname" | "realpath" | "diff" | "cmp" | "comm"
            | "nl" | "column" => Risk::ReadOnly,
            "touch" | "mkdir" | "cp" | "mv" | "ln" | "chmod" | "chown" | "chgrp" | "patch"
            | "tee" | "install" | "systemctl" | "crontab" => Risk::Mutating,
            _ => Risk::NetworkOrExec,
        }
    }
}

/// Turn one slot into a Segment, before any rule is applied.
pub(super) fn build_segment(words: Vec<String>, redirects: Vec<Redirection>) -> Segment {
    let mut words = words;
    let mut env = Vec::new();
    let mut wrappers = Vec::new();
    strip_wrappers(&mut words, &mut env, &mut wrappers);

    let program = if words.is_empty() {
        String::new()
    } else {
        words.remove(0)
    };
    let args = words;
    let mut risk = Risk::classify(&program, &args);
    if !redirects.is_empty() && risk < Risk::Mutating {
        risk = Risk::Mutating;
    }
    Segment {
        program,
        args,
        env,
        wrappers,
        redirects,
        risk,
        verdict: Verdict::Ask,
        rule: None,
    }
}
