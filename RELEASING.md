# Releasing

1. Squash-merge every PR, with a [Conventional Commit](https://www.conventionalcommits.org)
   as its title: `feat: …`, `fix: …`, `docs: …`, `ci: …`. A `!` marks a breaking
   change: `feat!: …`. Titles become the changelog, and decide the next version.
   While axolet is an alpha, each release is the next `0.1.0-alpha.N`. After that
   and before 1.0, a breaking change raises the minor, and anything else the patch.
2. After a `feat` or a `fix`, release-please opens a release PR with the new
   version and `CHANGELOG.md`, and keeps it up to date.
3. CI does not start by itself on that PR. Close it and open it again, wait for
   the checks, and squash-merge it with its title unchanged. If `main` moved
   since, press "Update branch", which starts CI. If release-please updated the
   PR itself, close it and open it again.
4. The merge makes the tag and the release, and adds an archive for each target.

If an archive is missing, for example because GitHub had no macOS runner, build
what the release doesn't have yet:

```sh
gh workflow run release.yml -f tag=v0.1.0-alpha.1
```

To end the alpha, set `"prerelease": false` in `release-please-config.json`, and
leave the lines next to it. With a `feat` or a `fix` since the last alpha, the
release PR is then for 0.1.0.

Two settings of the repo have to be so:

- Actions, General: "Allow GitHub Actions to create and approve pull requests"
  is on. Without it, release-please can't open the release PR.
- General, Pull Requests: the "Default commit message" for squash merging is
  "Pull request title" (API: `squash_merge_commit_title=PR_TITLE`). Otherwise a
  PR with one commit is merged with the title of that commit, and
  release-please may miss it.
