# PR Title & Commit Message Format

When writing a commit message or creating/updating a pull request that addresses a GitHub issue, include the issue number in the conventional commit scope:

`<type>(#<issue-number>-<scope>): <concise description>`

- Example: `feat(#35-web): disable auto map zoom and add Zoom to event button`
- Use the package or area name for `<scope>` (e.g., `web`, `api`, `db`, `migrations`, `consumer`).
- If no specific package applies, use `<type>(#<issue-number>): <concise description>`.
