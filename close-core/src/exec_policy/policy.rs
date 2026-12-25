use super::*;

impl Segment {
    /// One line that reads back like the command the shell would run: env
    /// assignments and wrappers in front, then the program and its arguments,
    /// then stdout redirections.
    ///
    /// Quotes are NOT re-added, so a word that contained a space is ambiguous
    /// here by design: this text is for a human sentence (segment 2 is the rm
    /// below) and for the approval log, not for re-parsing.
    pub fn display(&self) -> String {
        let mut parts: Vec<String> = Vec::new();
        parts.extend(self.env.iter().cloned());
        parts.extend(self.wrappers.iter().cloned());
        if !self.program.is_empty() {
            parts.push(self.program.clone());
        }
        parts.extend(self.args.iter().cloned());
        let mut text = parts.join(" ");
        for redirect in &self.redirects {
            text.push_str(if redirect.append { " >> " } else { " > " });
            text.push_str(&redirect.target);
        }
        // A redirect-only segment (no program) would otherwise read with a
        // leading space.
        text.trim().to_string()
    }
}

impl Rule {
    /// Build a rule. program is the basename to match, or "*".
    pub fn new(id: impl Into<String>, action: Verdict, program: impl Into<String>) -> Self {
        Self {
            id: id.into(),
            action,
            program: program.into(),
            args_prefix: Vec::new(),
            args_any: Vec::new(),
        }
    }

    /// Require the leading arguments to glob-match these patterns in order.
    pub fn with_args_prefix(mut self, patterns: &[&str]) -> Self {
        self.args_prefix = patterns.iter().map(|p| (*p).to_string()).collect();
        self
    }

    /// Require at least one argument to glob-match one of these patterns.
    pub fn with_args_any(mut self, patterns: &[&str]) -> Self {
        self.args_any = patterns.iter().map(|p| (*p).to_string()).collect();
        self
    }

    /// Does this rule apply to the given program and arguments?
    ///
    /// An empty program (a redirect-only segment) never matches, so a wildcard
    /// rule cannot accidentally allow "> /etc/passwd". Matching is pure string
    /// work: no filesystem access, no PATH lookup.
    pub fn matches(&self, program: &str, args: &[String]) -> bool {
        if program.is_empty() {
            return false;
        }
        if self.program != "*" && basename(&self.program) != basename(program) {
            return false;
        }
        if args.len() < self.args_prefix.len() {
            return false;
        }
        for (pattern, arg) in self.args_prefix.iter().zip(args) {
            if !glob_matches(pattern, arg) {
                return false;
            }
        }
        if !self.args_any.is_empty()
            && !args
                .iter()
                .any(|arg| self.args_any.iter().any(|p| glob_matches(p, arg)))
        {
            return false;
        }
        true
    }

    /// How tightly this rule is written: (args_prefix length, args_any length).
    ///
    /// Used only to pick between rules that already carry the same action, so
    /// that "allow cargo test" beats "allow cargo" for "cargo test".
    pub(super) fn specificity(&self) -> (usize, usize) {
        (self.args_prefix.len(), self.args_any.len())
    }
}

impl Policy {
    /// Build a policy from an explicit rule list. Order is meaningful among
    /// equally specific rules (the first one wins).
    pub fn new(rules: Vec<Rule>) -> Self {
        Self { rules }
    }

    /// The built-in rule set: read, build and test are allowed, publishing is a
    /// question, and the classic ways to lose data are refused.
    ///
    /// Chosen to be a sane default for a coding agent, not a security boundary:
    /// a caller that needs a different posture should pass its own rules.
    pub fn builtin() -> Self {
        Self::new(vec![
            Rule::new("allow-cargo-test", Verdict::Allow, "cargo").with_args_prefix(&["test"]),
            Rule::new("allow-cargo-check", Verdict::Allow, "cargo").with_args_prefix(&["check"]),
            Rule::new("allow-cargo-build", Verdict::Allow, "cargo").with_args_prefix(&["build"]),
            Rule::new("ask-cargo-publish", Verdict::Ask, "cargo").with_args_prefix(&["publish"]),
            Rule::new("deny-rm-recursive", Verdict::Deny, "rm").with_args_any(&[
                "-r*",
                "-R*",
                "-f*",
                "--recursive*",
                "--force*",
            ]),
            Rule::new("deny-git-push-force", Verdict::Deny, "git")
                .with_args_prefix(&["push"])
                .with_args_any(&["--force*", "-f"]),
            Rule::new("deny-curl", Verdict::Deny, "curl"),
        ])
    }

    /// The rules this policy decides with, in precedence-tie order.
    pub fn rules(&self) -> &[Rule] {
        &self.rules
    }

    /// True when no rule is configured.
    ///
    /// The gate uses this as its do-nothing-new check: an empty policy MUST
    /// leave the approval path exactly as it was, so the caller can rely on
    /// no rules meaning no behaviour change rather than on a guess.
    pub fn is_empty(&self) -> bool {
        self.rules.is_empty()
    }

    /// Build a policy from prefix lists, mirroring crate::permission_rules.
    ///
    /// An entry is split on whitespace: the first word is the program (matched
    /// on the basename, so cargo covers /usr/local/bin/cargo), the rest are
    /// position-by-position argument globs. The entry cargo test therefore
    /// allows the cargo test segment (and cargo test --lib), while rm -rf*
    /// denies an rm whose first argument starts with -rf.
    ///
    /// A star or question mark inside a word is a wildcard on purpose: it is
    /// the only way a prefix list can cover a family of flags.
    pub fn from_prefix_lists(allow: &[String], deny: &[String]) -> Self {
        let mut rules: Vec<Rule> = Vec::with_capacity(allow.len() + deny.len());
        for (ordinal, prefix) in deny.iter().enumerate() {
            if let Some(rule) = prefix_rule(Verdict::Deny, prefix, ordinal) {
                rules.push(rule);
            }
        }
        for (ordinal, prefix) in allow.iter().enumerate() {
            if let Some(rule) = prefix_rule(Verdict::Allow, prefix, ordinal) {
                rules.push(rule);
            }
        }
        Self::new(rules)
    }

    /// The prefix lists from the environment (see [`ALLOW_ENV`] / [`DENY_ENV`]).
    ///
    /// Nothing configured -- the default -- yields an EMPTY policy, and the gate
    /// then keeps its previous behaviour untouched. Cached once per process,
    /// exactly like crate::permission_rules, so this costs nothing to re-read.
    pub fn from_env() -> Self {
        static CACHE: OnceLock<Policy> = OnceLock::new();
        CACHE
            .get_or_init(|| {
                let list = |key: &str| -> Vec<String> {
                    std::env::var(key)
                        .ok()
                        .map(|raw| {
                            raw.split(';')
                                .map(str::trim)
                                .filter(|entry| !entry.is_empty())
                                .map(str::to_string)
                                .collect()
                        })
                        .unwrap_or_default()
                };
                Policy::from_prefix_lists(&list(ALLOW_ENV), &list(DENY_ENV))
            })
            .clone()
    }

    /// Split a shell command and decide every simple command in it.
    ///
    /// Returns one Segment per simple command, in the order the shell would run
    /// them, or an empty vector when the command holds nothing to run (empty
    /// string, whitespace, a lone ";").
    ///
    /// Errors are structural, never policy opinions: see PolicyError. This
    /// function does no IO and cannot block.
    pub fn decide(&self, command: &str) -> Result<Vec<Segment>, PolicyError> {
        self.decide_at(command, 0)
    }

    /// `decide`, carrying the substitution depth so recursion is bounded.
    pub(super) fn decide_at(
        &self,
        command: &str,
        depth: usize,
    ) -> Result<Vec<Segment>, PolicyError> {
        if depth > MAX_SUBSTITUTION_DEPTH {
            return Err(PolicyError::TooDeepNesting {
                max: MAX_SUBSTITUTION_DEPTH,
            });
        }
        if command.len() > MAX_COMMAND_LEN {
            return Err(PolicyError::TooLong {
                len: command.len(),
                max: MAX_COMMAND_LEN,
            });
        }
        let (tokens, nested) = tokenize(command)?;
        let slots = group(&tokens)?;
        let mut out = Vec::new();
        for (index, slot) in slots.into_iter().enumerate() {
            // v3.0.6 (P0-1): the commands inside this segment's `$(…)` run
            // before it, in a subshell, and they are decided FIRST so their
            // verdict joins the fold. This is what makes an allow rule for
            // `cargo test` unable to speak for the `rm -rf` in
            // `cargo test $(rm -rf …)`: the inner command is a segment of its
            // own, and the aggregate is the worst segment.
            for (_, inner) in nested.iter().filter(|(owner, _)| *owner == index) {
                out.extend(self.decide_at(inner, depth + 1)?);
            }
            let mut segment = build_segment(slot.words, slot.redirects);
            let (verdict, rule) = self.evaluate(&segment.program, &segment.args);
            segment.verdict = verdict;
            segment.rule = rule;
            out.push(segment);
        }
        // A substitution can also sit in a slot group() dropped (a trailing
        // `;` produces no segment); nothing runs in that case, and an inner
        // command that produced no segment runs nothing either.
        Ok(out)
    }

    /// Pick the verdict for one simple command.
    ///
    /// Key order is (action rank, specificity). Using the rank first is what
    /// makes a Deny rule able to catch a command an Allow rule also covers: a
    /// broad allow must never be able to punch a hole in a narrow deny.
    pub(super) fn evaluate(&self, program: &str, args: &[String]) -> (Verdict, Option<String>) {
        let mut best: Option<(u8, (usize, usize), &Rule)> = None;
        for rule in &self.rules {
            if !rule.matches(program, args) {
                continue;
            }
            let key = (action_rank(rule.action), rule.specificity());
            let is_better = match best {
                None => true,
                Some((rank, spec, _)) => key > (rank, spec),
            };
            if is_better {
                best = Some((key.0, key.1, rule));
            }
        }
        match best {
            Some((_, _, rule)) => (rule.action, Some(rule.id.clone())),
            None => (Verdict::Ask, None),
        }
    }
}

/// Fold the decisions of several segments into the one verdict the tool call
/// gets: Deny beats Ask beats Allow, because a compound command is only as safe
/// as its worst part. An empty slice is Allow -- there is nothing to run.
pub fn worst_verdict(segments: &[Segment]) -> Verdict {
    let mut worst = Verdict::Allow;
    for segment in segments {
        if action_rank(segment.verdict) > action_rank(worst) {
            worst = segment.verdict;
        }
    }
    worst
}

/// Ordering used for precedence: bigger wins.
pub(super) fn action_rank(verdict: Verdict) -> u8 {
    match verdict {
        Verdict::Allow => 0,
        Verdict::Ask => 1,
        Verdict::Deny => 2,
    }
}

/// Last path component, so a rule written as "cargo" matches "/opt/bin/cargo".
pub(super) fn basename(program: &str) -> &str {
    program.rsplit('/').next().unwrap_or(program)
}

/// One prefix-list entry as a Rule. None for an entry with no words.
///
/// The id is stable and readable (deny-prefix-0:rm -rf*) because it is quoted
/// back to the user when a deny rule refuses a segment.
pub(super) fn prefix_rule(action: Verdict, prefix: &str, ordinal: usize) -> Option<Rule> {
    let mut words = prefix.split_whitespace();
    let program = words.next()?;
    let args_prefix: Vec<&str> = words.collect();
    let action_name = match action {
        Verdict::Allow => "allow",
        Verdict::Deny => "deny",
        Verdict::Ask => "ask",
    };
    let id = format!("{action_name}-prefix-{ordinal}:{prefix}");
    Some(Rule::new(id, action, program).with_args_prefix(&args_prefix))
}

/// First argument that is not an option -- the subcommand of git, cargo, pip.
pub(super) fn subcommand(args: &[String]) -> Option<&str> {
    args.iter()
        .find(|arg| !arg.starts_with('-'))
        .map(|arg| arg.as_str())
}

/// Glob match with '*' (any run, including empty) and '?' (one character).
///
/// Iterative, so a pathological pattern cannot blow the stack, and O(n*m) which
/// is fine for command-length inputs.
pub(super) fn glob_matches(pattern: &str, text: &str) -> bool {
    let pattern: Vec<char> = pattern.chars().collect();
    let text: Vec<char> = text.chars().collect();
    let (mut pi, mut ti) = (0usize, 0usize);
    let mut star: Option<usize> = None;
    let mut resume = 0usize;

    while ti < text.len() {
        if pi < pattern.len() && (pattern[pi] == '?' || pattern[pi] == text[ti]) {
            pi += 1;
            ti += 1;
        } else if pi < pattern.len() && pattern[pi] == '*' {
            star = Some(pi);
            pi += 1;
            resume = ti;
        } else if let Some(star_at) = star {
            pi = star_at + 1;
            resume += 1;
            ti = resume;
        } else {
            return false;
        }
    }
    while pi < pattern.len() && pattern[pi] == '*' {
        pi += 1;
    }
    pi == pattern.len()
}
