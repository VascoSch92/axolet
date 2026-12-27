#!/bin/sh
# Builds the docs into site/, or shows them while you write:
#   docs/build.sh serve
# uv gets what it needs: https://docs.astral.sh/uv/
set -eu
cd "$(dirname "$0")/.."
[ $# -gt 0 ] || set -- build --strict

uv run --no-project docs/cli.py \
  crates/eft/tests/snapshots/help__the_help_of_each_command.snap > docs/pages/tui/cli.md

exec uvx zensical==0.1.7 "$@"
