# Close Agent Governance

Copyright (c) 2026 NullVektor.

This document records how decisions are made in the Close Agent project. It is
kept short on purpose and is changed only with a public record.

## BDFL and decision roles

Close Agent is led by a Benevolent Dictator For Life (BDFL) — the project
founder, acting through NullVektor. The BDFL has final authority on
licensing, trademark, roadmap, releases, security and changes to this document.

The BDFL acts through the GitHub account **dhs98800-droid**, which is the
project lead's account: the BDFL of NullVektor (the "N team"), acting through
NullVektor. This repository (`dhs98800-droid/close-agent-releases`) is
operated by that account on behalf of the organization; releases and the
signed update manifest are published under the NullVektor name. See
`NOTICE.md` § *Organization & ownership* for the full notice.

Day to day the BDFL acts as a fallback decision role, not as a chief executive:
maintainers and contributors decide ordinary technical and documentation matters
through issues and pull requests, and the BDFL steps in only when reviewers
cannot reach a decision, when a change touches a reserved topic (licensing,
trademark, security or release policy), or when the project's invariants are at
risk.

The BDFL may name a successor in this file or in another public project record.
Until a successor is named, one trusted backup maintainer holds emergency write
access and can land security patches through the private path in
`docs/security.md`. The successor inherits the BDFL's final authority.

## Public decisions and private communication

- Technical decisions are made in public issues and pull requests. Decisions
  that change behavior, policy or the public record are written down in the
  repository (issues, pull requests, changelog or this document).
- Private channels exist only for security reports, conduct reports and other
  sensitive material. A summary is published to the community after redacting
  names, secrets and exploit details.
- GitHub is the canonical home for source, issues, discussions, releases and
  the public weekly digest. Other channels point back to GitHub; technical
  questions and answers must land in GitHub Issues or Discussions, not only in
  a chat group.
- Automated triage may deduplicate and label issues in the background, but it
  must produce a public weekly report.

## Licensing and contributions

Close Agent is dual-licensed under MIT OR Apache-2.0. That license stays for
released versions. Contributions are accepted under the Individual Contributor
License Agreement (ICLA) in `CONTRIBUTING.md`, which grants broad copyright and
patent licenses and the right to relicense and republish the project under
different terms in the future, without requiring copyright assignment.

During the initial release phase the project primarily collects issue reports
and bug feedback and does not actively recruit code contributions.

## Release lines and cadence

Releases run on two lines:

- **Fast line (weekly)**: rolling / pre-release tags, CLI or source tag only,
  without the three-platform installers.
- **Stable line (biweekly or monthly)**: full tag with three-platform assets
  and a changelog.

The weekly rhythm is: feedback collection Monday through Thursday; changes on
Thursday evening; automated regression plus a small number of human smoke tests
on Friday; release on Sunday evening only when everything is green. Release
decisions are not made on Sunday evening.

Only the latest series receives fixes. Older series are not maintained with
backports except for critical security fixes at the BDFL's discretion, recorded
publicly.

## Trademark and plugin signing

Trademark and naming rules, including who may use "Close Agent Plugin Market"
and the key rotation and revocation process, live in `TRADEMARK.md`. The BDFL
holds the root signing key for `close plugin keygen` and `close plugin sign`.
Community plugin indexes maintain their own `index.json` and their own review,
and users verify plugin hashes locally.

## Changes to this document

Changes to `GOVERNANCE.md` or `TRADEMARK.md` are proposed through an issue or
pull request and require BDFL approval. Every change is recorded in the public
repository history.
