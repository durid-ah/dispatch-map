# Stacked PRs

When creating, updating, rebasing, submitting, or otherwise managing stacked pull requests (or when the user mentions stacked PRs), use the `gh stack` CLI extension instead of manual `git rebase` / `gh pr` stacking workarounds.

- Run `gh stack --help` (or `gh stack <subcommand> --help`) if unsure of exact subcommands or flags rather than guessing them.
- Combine with the repository's PR title and commit message convention in `.agents/rules/pr-title-format.md`.
