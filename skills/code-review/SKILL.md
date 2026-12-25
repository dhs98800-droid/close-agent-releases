---
name: code-review
description: Review a diff or a file for concrete defects, not style preferences.
when_to_use: the user asks for a review, or you are about to call your own work done
triggers: review, code review, diff, audit, pull request
tags: review, code
version: 1
allowed-tools: read_file, grep_files, git_diff, git_status
---

# Code review

Review the change, not the author. Every finding needs a location and a reason.

## Procedure

1. Read the diff first (git_diff). If there is no diff, read the files the user
   named and say so — do not invent a scope.
2. For each hunk, answer three questions:
   - What can this code do that it could not do before?
   - What input makes it fail, hang, or write the wrong file?
   - Is there a test that would have caught that input?
3. Rank findings: **blocker** (wrong result / data loss / security) →
   **major** (breaks a documented contract) → **minor** (cost, clarity).
4. Quote the smallest exact snippet per finding and give the file:line.
5. Do not rewrite the code. Describe the move; the author writes it.

## Output

    VERDICT: SHIP | FIX-FIRST | STOP
    BLOCKERS: <count> (each with file:line and the failing input)
    MAJOR:    <count>
    MINOR:    <count>
    UNVERIFIED: what you could not check and why

## Boundaries

- Style preferences are not findings unless the repository documents them.
- A test that only exercises the happy path is a finding, not a pass.
- "Looks fine" is not a review. Name what you checked.
