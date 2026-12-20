# Submission workflow

Before committing, inspect the current branch, working tree, recent commit subjects,
and the complete staged and unstaged diffs. Keep existing user changes intact.

Run `cargo fmt --all` and confirm `cargo fmt --all -- --check` passes. Run the
relevant tests and `cargo clippy --all-targets -- -D warnings` when Rust code
changes. Resolve failures before committing; do not dismiss formatting failures as
line-ending warnings.

Review every changed file for personal or machine-specific information. Remove
user names, account handles, email addresses, local absolute paths, private
artifact locations, and identifying client or workspace details from tracked
source, documentation, examples, and commit messages. Keep sensitive evidence in
local, ignored records and describe it generically in public documentation.

Group changes by independently reviewable functionality. Use the repository's
recent Conventional Commit style (`feat:`, `fix:`, `refactor:`, or `test:`), stage
only the files for that group, and inspect the staged diff before committing.
Choose the smallest number of commits that keeps functional groups clear, and
match an explicitly requested commit count. After committing, verify the commit
subjects, changed-file groups, and that the working tree is clean.

Only rewrite existing commits when the user explicitly requests it. Prefer a
soft reset when undoing local commits so their file changes remain available for
correction and review.
