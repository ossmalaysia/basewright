---
name: daily-release
description: Basewright's daily merge and release run. Use when asked to run the daily release, merge the PRs that are ready, or cut the day's release. Merges every open PR that passes the checks below, then releases what is in release-notes.json's next entry as the next patch version.
---

# Daily merge and release

A scheduled run does this once a day. Run it the same way by hand. It has two
parts: merge what is ready, then release what is merged. Each part is safe to
stop at any point: anything not done is picked up by the next run.

Use `gh api` for GitHub (REST only). Every commit is signed off
(`git commit -s`): the `dco` check fails a PR without it.

## 0. Before starting

- Fetch `main`. Find the last release: `git tag --sort=-v:refname | head -1`.
- **Stop the release part** (still do the merge part) if an open PR already
  bumps the version (its title starts with `Release ` or it changes the
  `version` line of `Cargo.toml`): a person is releasing by hand. Never merge
  such a PR yourself.
- Stop entirely if a run of this job is already working (an open PR from a
  branch named `claude/daily-release-*`). Report it and end.

## 1. Merge what is ready

List open PRs on `main`:
`gh api "repos/ossmalaysia/basewright/pulls?state=open&base=main&per_page=100"`.

A PR is **ready** when all of these hold:

1. Not a draft, and its title does not start with `WIP`.
2. No `hold` or `do-not-merge` label.
3. Its branch is in this repository (`head.repo.full_name` is
   `ossmalaysia/basewright`), and its author is `dependabot[bot]` or has
   `author_association` `OWNER`, `MEMBER` or `COLLABORATOR`. Anyone else's PR
   waits for a person, even when it is green.
4. It does not bump the version (see step 0).
5. `GET pulls/<n>` shows `mergeable: true` and `mergeable_state: clean`.
   `unknown` means GitHub is still computing: read it again after a minute.
6. Every check run on the head commit
   (`commits/<head sha>/check-runs?per_page=100`) is `completed` with
   conclusion `success`, `skipped` or `neutral`, and `test` is among them
   with `success`. CI runs on push, so a PR with no runs has not been tested:
   not ready.

Merge ready PRs one at a time, oldest first, with a merge commit, pinned to
the commit that was tested:

```
gh api -X PUT repos/ossmalaysia/basewright/pulls/<n>/merge -f merge_method=merge -f sha=<head sha>
```

After each merge, read the next PR's state again before merging it: an earlier
merge can make it conflict.

### PRs that are not ready

- **Conflicts only in `release-notes.json`** (and the generated
  `site/public/releases.html` and `site/public/index.html`), on a branch in
  this repository whose author is the owner or a member: merge `main` into the
  branch, keep both sides' `next.changes` (each item once, `main`'s first),
  run `node scripts/release-notes.mjs`, then `--check`, commit with `-s` and
  push to that branch. CI starts on the push. When it finishes green (allow up
  to two hours, then leave it for tomorrow), check the PR again and merge it.
- **Dependabot PRs that conflict** (usually `Cargo.lock`): leave them.
  Dependabot rebases its own PRs, and a later run merges them once green.
- **Anything else** (other conflicts, failing or missing checks, drafts):
  leave it alone. List it in the report with the reason.

Never force-push, never change another person's commits, never skip or turn
off a test to make a PR green.

## 2. Release what is merged

Fetch `main` again. Release only when **`next` in `release-notes.json` has
changes**, or a merged PR since the last tag fixes a security problem (a
Dependabot security update, or a `security` label). Otherwise report "nothing
to release" and end.

1. Make sure every PR merged since the last tag that people will notice has a
   line in `next`, using the `release-notes` skill
   (`.claude/skills/release-notes/SKILL.md`). Dependency bumps are left out,
   unless they fix a security problem: then one line, such as "Updated `ureq`
   to fix a security problem in HTTPS requests".
2. The version is the last tag's patch number plus one (`v0.0.14` gives
   `0.0.15`). Check that tag does not exist yet.
3. Branch `claude/daily-release-<version>` from `main`. Follow the
   release-notes skill's "Preparing a release": the version in `Cargo.toml`,
   the workspace crates in `Cargo.lock` and `npm/package.json`; move `next`
   into a new first entry with today's date (Asia/Kuala_Lumpur) and a
   one-sentence summary of what the release gives people; run
   `node scripts/release-notes.mjs` and `--check`.
4. Commit with `-s` as `Release <version>: <a few words>`, push, and open a
   PR titled the same, its body the release's changes.
5. Wait for its checks (the same rule as step 1.6). If any fails, do not
   merge or tag: leave the PR open and report what failed.
6. When green and `clean`, merge it with a merge commit pinned to its head
   sha.
7. Tag the merge commit and push the tag, which starts the build workflow's
   release jobs:
   `git fetch origin main && git tag -a v<version> -m v<version> origin/main && git push origin v<version>`.
   If the push is refused, create the tag with the API instead
   (`git/tags`, then `git/refs` with `ref=refs/tags/v<version>`). Do not use a
   workflow's own token for this: a tag pushed by `GITHUB_TOKEN` does not start
   other workflows.
8. Watch the `build` run for the tag until it ends. Check the GitHub release
   has the programs for all four targets and the Worker bundle, and
   `npm view @ossmalaysia/basewright version` shows the new version. If a job
   failed, report it: do not delete or move the tag.

## 3. Report

End with a short report:

- Released: the version and the release link, or why nothing was released.
- Merged: each PR, number and title.
- Waiting: each PR not merged and why (draft, failing check, conflict, not
  from a member, a person releasing by hand).
- Anything a person needs to do.
