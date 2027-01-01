#!/usr/bin/env bash
# Prints which of ci.yml's jobs a change needs, as `job=true` lines for
# $GITHUB_OUTPUT. Only pull requests are narrowed: in the merge queue and on
# main every job runs, except that main leaves the images to publish.yml, which
# builds and starts all four for the newest push. A file nobody has listed here runs
# every job too, so forgetting to add one costs time, not a missed failure.
#
# It compares the pull request's merge commit with its base, so check out with
# `fetch-depth: 2`. Pass file names as arguments to see what they would run.
set -euo pipefail

jobs=(lint test openapi images e2e mcp extensions)
declare -A needed
need() { for job in "$@"; do needed[$job]=1; done; }

if [[ $# -gt 0 ]]; then
	files=$(printf '%s\n' "$@")
elif [[ ${GITHUB_EVENT_NAME:?} == pull_request && ${GITHUB_BASE_REF:?} == main ]]; then
	# A pull request into another branch runs everything: pointing it at main
	# later starts no new run, and what it was built on would go unchecked.
	# Without rename detection, a moved file counts at both of its paths.
	files=$(git diff --name-only --no-renames HEAD^1 HEAD)
else
	files=
fi

if [[ -z $files ]]; then
	need "${jobs[@]}"
	[[ ${GITHUB_EVENT_NAME:?} != push ]] || unset 'needed[images]'
fi
while IFS= read -r file; do
	case $file in
	'') ;;
	# CI itself: this file, the other scripts and the workflow that runs them.
	.github/ci/* | .github/scripts/* | .github/ci-budgets.json | .github/workflows/ci.yml | .config/nextest.toml) need "${jobs[@]}" ;;
	# Nothing in ci.yml reads these. In a pull request they have no other check.
	docs/* | .claude/* | .github/* | LICENSE | README.md | AGENTS.md | CLAUDE.md | .gitignore) ;;
	# The weekly fuzz run builds this one, on a nightly toolchain.
	fuzz/*) ;;
	e2e/*) need e2e ;;
	mcp/*) need mcp ;;
	extensions/*) need extensions ;;
	openapi.yaml | redocly.yaml) need openapi lint test e2e mcp ;;
	Dockerfile | .dockerignore) need images e2e ;;
	deploy/server/*) need images ;;
	deploy/*) ;;
	Cargo.toml | Cargo.lock | crates/*/Cargo.toml | crates/*/build.rs) need lint test images e2e ;;
	# The extension contract, which the SDK's bindings are generated from.
	crates/chek-sources/wit/*) need lint test e2e extensions ;;
	# The npm package bundles the server's prompts.
	crates/chek-server/src/mcp/prompts.json) need lint test e2e mcp ;;
	crates/*) need lint test e2e ;;
	*) need "${jobs[@]}" ;;
	esac
done <<< "$files"

# The image build only sees the files the Dockerfile copies, so code that starts
# to include another file builds everywhere but there.
if [[ $# -eq 0 && $GITHUB_EVENT_NAME == pull_request ]] \
	&& git diff HEAD^1 HEAD -- crates | grep -E '^\+.*include(_str|_bytes)?!' > /dev/null; then
	need images
fi

# Main's cache has the dependencies already built, unless they're what changed.
# Building those optimized takes five minutes, so a pull request that changes
# them builds them unoptimized. The merge queue builds what gets published.
if [[ -n $files ]] && grep -E '^(Cargo\.(toml|lock)|crates/[^/]+/Cargo\.toml)$' <<< "$files" > /dev/null; then
	echo opt-level=0
else
	echo opt-level=3
fi
for job in "${jobs[@]}"; do
	echo "$job=$([[ -n ${needed[$job]:-} ]] && echo true || echo false)"
done
