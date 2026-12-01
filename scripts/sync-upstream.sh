#!/bin/sh
# Fork only: merge herdrdev/herdr-core master into the current branch.
# Merges, never rebases, resets or pushes, so fork commits are kept.
# On a conflict the merge is left in progress: resolve, then `git commit`.
set -eu
url=https://github.com/herdrdev/herdr-core.git

cd "$(git rev-parse --show-toplevel)"
branch=$(git branch --show-current)
if [ -z "$branch" ]; then
  echo "sync-upstream: check out a branch first" >&2
  exit 1
fi

if [ -n "$(git status --porcelain --untracked-files=no)" ]; then
  echo "sync-upstream: commit or stash your changes first" >&2
  exit 1
fi

if ! git remote get-url upstream >/dev/null 2>&1; then
  git remote add upstream "$url"
fi
# Never push to the parent repository by accident.
git remote set-url --push upstream DISABLED

git fetch --no-tags upstream master

if git merge-base --is-ancestor upstream/master HEAD; then
  echo "sync-upstream: $branch already contains upstream/master"
  exit 0
fi

git merge --no-ff --no-edit -m "merge: upstream/master into $branch" upstream/master
