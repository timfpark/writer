#!/bin/sh
# Host-side initialization run by devcontainer.json's initializeCommand before
# container creation. Ensures node_modules mountpoints exist as the host user
# and exposes a linked worktree's common .git directory at an ignored path the
# container can bind-mount without colliding with main checkouts or CI.
set -eu

script_dir=$(CDPATH='' cd -- "$(dirname -- "$0")" && pwd)
root=$(CDPATH='' cd -- "$script_dir/.." && pwd)

mkdir -p \
  "$root/webapp/node_modules" \
  "$root/tools/node_modules" \
  "$root/.local/devcontainer"

git_common_link="$root/.local/devcontainer/git-common"
if [ -L "$git_common_link" ] || [ -f "$git_common_link" ]; then
  rm -f -- "$git_common_link"
elif [ -d "$git_common_link" ]; then
  rm -rf -- "$git_common_link"
fi

linked=false
if [ -f "$root/.git" ]; then
  if ! command -v git >/dev/null 2>&1; then
    printf 'init-host: warning: %s is a linked Git worktree, but git is not on PATH; falling back to empty placeholder\n' "$root/.git" >&2
  else
    raw_common=$(git -C "$root" rev-parse --git-common-dir 2>/dev/null) || raw_common=""
    if [ -n "$raw_common" ]; then
      case "$raw_common" in
        /*) candidate=$raw_common ;;
        *) candidate="$root/$raw_common" ;;
      esac
      if abs_common=$(CDPATH='' cd -- "$candidate" 2>/dev/null && pwd -P) && [ -d "$abs_common" ]; then
        ln -s "$abs_common" "$git_common_link"
        linked=true
      fi
    fi
    if [ "$linked" = false ]; then
      printf 'init-host: warning: could not resolve common .git directory for linked worktree %s; falling back to empty placeholder\n' "$root" >&2
    fi
  fi
fi

if [ "$linked" = false ]; then
  mkdir -p "$git_common_link"
fi
