#!/bin/sh
# Container-side initialization run by devcontainer.json's onCreateCommand.
# Makes container-scoped node_modules volumes writable by the container user,
# creates CARGO_TARGET_DIR, and links a worktree's mounted common .git dir into
# the sibling path referenced by its relative .git file.
set -eu

script_dir=$(CDPATH='' cd -- "$(dirname -- "$0")" && pwd)
workspace=$(CDPATH='' cd -- "$script_dir/.." && pwd)
workspaces_root=$(dirname -- "$workspace")
common_mount="${WRITER_GIT_COMMON_MOUNT:-$workspaces_root/.writer-git-common/.git}"

user=$(id -un)
group=$(id -gn)

for dir in "$workspace/webapp/node_modules" "$workspace/tools/node_modules"; do
  if [ -d "$dir" ] && [ ! -w "$dir" ]; then
    sudo chown "$user:$group" "$dir"
  fi
done

if [ -n "${CARGO_TARGET_DIR:-}" ]; then
  mkdir -p "$CARGO_TARGET_DIR"
fi

if [ -f "$workspace/.git" ] && [ -d "$common_mount/worktrees" ]; then
  gitdir_line=$(sed -n 's/^gitdir:[[:space:]]*//p' "$workspace/.git" | head -n 1 | tr -d '\r')
  case "$gitdir_line" in
    ../*/.git/worktrees/*)
      rest=${gitdir_line#../}
      parent_repo=${rest%%/.git/worktrees/*}
      case "$parent_repo" in
        "" | "." | ".." | */*)
          printf 'init-container: unexpected parent repo name in .git: %s\n' "$gitdir_line" >&2
          exit 1
          ;;
      esac
      expected_gitdir="$workspace/$gitdir_line"
      if [ ! -d "$expected_gitdir" ]; then
        parent_dir="$workspaces_root/$parent_repo"
        parent_git="$parent_dir/.git"
        if [ ! -e "$parent_git" ] && [ ! -L "$parent_git" ]; then
          if [ -w "$workspaces_root" ]; then
            mkdir -p "$parent_dir"
            ln -s "$common_mount" "$parent_git"
          else
            sudo mkdir -p "$parent_dir"
            sudo ln -s "$common_mount" "$parent_git"
          fi
        fi
      fi
      ;;
  esac
fi

# Bind-mounted workspaces can report a different owner UID inside the container
# (for example root on macOS VirtioFS), which makes Git refuse commands until
# the workspace path is marked safe.
if command -v git >/dev/null 2>&1; then
  if ! git config --global --get-all safe.directory 2>/dev/null | grep -Fxq -- "$workspace"; then
    git config --global --add safe.directory "$workspace"
  fi
fi
