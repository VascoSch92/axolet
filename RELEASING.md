# Releasing

1. Squash-merge every PR, with a [Conventional Commit](https://www.conventionalcommits.org)
   as its title: `feat: …`, `fix: …`, `docs: …`, `ci: …`. A `!` marks a breaking
   change: `feat!: …`. Titles become the changelog, and decide the next version.
   Before 1.0, a breaking change raises the minor, and anything else the patch.
2. After a `feat` or a `fix`, release-please opens a release PR with the new
   version and `CHANGELOG.md`, and keeps it up to date.
3. CI does not start by itself on that PR. Close it and open it again, wait for
   the checks, and squash-merge it with its title unchanged. If `main` moved
   since, the PR was updated: do this again.
4. The merge makes the tag and the release, and adds an archive for each target.

If an archive is missing, for example because GitHub had no macOS runner, build
what the release doesn't have yet:

```sh
gh workflow run release.yml -f tag=v0.1.0
```

In the repo's settings, "Allow GitHub Actions to create and approve pull
requests" has to be on (Actions, General), and the default message of a squash
merge should be the title of the PR (General, Pull Requests).
