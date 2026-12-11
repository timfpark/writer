//! Command-line argument parsing and usage text for `writer-server`.

use std::ffi::OsString;
use std::path::{Path, PathBuf};

use crate::StorageBackendKind;

const USAGE: &str = "Usage:
  writer-server
      Start the Writer HTTP service on 127.0.0.1:$WRITER_PORT (default 8888).
      Select the storage backend with WRITER_STORAGE=filesystem|sqlite.

  writer-server copy --from <filesystem|sqlite> --from-dir <dir> \\
                     --to <filesystem|sqlite> --to-dir <dir> [--workspace-only]
      Copy a stopped workspace (and agent state unless --workspace-only is set)
      from one backend to an empty destination and verify the copy.";

const COPY_USAGE: &str = "Usage: writer-server copy --from <filesystem|sqlite> --from-dir <dir> \\
                          --to <filesystem|sqlite> --to-dir <dir> [--workspace-only]

Copies a workspace from one storage backend into an empty destination while
holding both backends' ownership locks, verifies the destination's tree,
document revisions, content, snapshot SHA-256 digests, and agent counts
against the source, and never modifies the source.

Options:
  --from <filesystem|sqlite>  Source storage backend
  --from-dir <dir>            Source data folder
  --to <filesystem|sqlite>    Destination storage backend
  --to-dir <dir>              Destination data folder (must be empty)
  --workspace-only            Copy only folders and Markdown documents, omitting agent state
  -h, --help                  Show this help message";

/// Top-level usage text printed by `writer-server --help`.
pub fn usage_text() -> &'static str {
    USAGE
}

/// Subcommand usage text printed by `writer-server copy --help`.
pub fn copy_usage_text() -> &'static str {
    COPY_USAGE
}

/// Validated arguments for `writer-server copy`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CopyCommandConfig {
    pub from_backend: StorageBackendKind,
    pub from_dir: PathBuf,
    pub to_backend: StorageBackendKind,
    pub to_dir: PathBuf,
    pub workspace_only: bool,
}

/// Parsed top-level CLI command for `writer-server`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum CliCommand {
    Serve,
    Help,
    CopyHelp,
    Copy(CopyCommandConfig),
}

/// Parses process command-line arguments (excluding argv\[0\]).
pub fn parse_cli_args_from_env() -> Result<CliCommand, String> {
    let args: Vec<OsString> = std::env::args_os().skip(1).collect();
    parse_cli_args(&args)
}

/// Parses command-line arguments (excluding argv\[0\]) into a [`CliCommand`].
pub fn parse_cli_args(args: &[OsString]) -> Result<CliCommand, String> {
    let Some(first) = args.first() else {
        return Ok(CliCommand::Serve);
    };

    match first.to_str() {
        Some("-h" | "--help") if args.len() == 1 => Ok(CliCommand::Help),
        Some("copy") => parse_copy_args(&args[1..]),
        _ => Err("unknown command or arguments; run with --help for usage".to_owned()),
    }
}

fn parse_copy_args(args: &[OsString]) -> Result<CliCommand, String> {
    let mut from_backend: Option<StorageBackendKind> = None;
    let mut from_dir: Option<PathBuf> = None;
    let mut to_backend: Option<StorageBackendKind> = None;
    let mut to_dir: Option<PathBuf> = None;
    let mut workspace_only = false;

    let mut i = 0;
    while i < args.len() {
        let Some(flag) = args[i].to_str() else {
            return Err("command arguments must be valid Unicode".to_owned());
        };
        match flag {
            "-h" | "--help" => return Ok(CliCommand::CopyHelp),
            "--workspace-only" => {
                workspace_only = true;
                i += 1;
            }
            "--from" | "--to" => {
                let value = args
                    .get(i + 1)
                    .and_then(|v| v.to_str())
                    .ok_or_else(|| format!("{flag} requires 'filesystem' or 'sqlite'"))?;
                let parsed = StorageBackendKind::parse(value)
                    .ok_or_else(|| format!("{flag} must be 'filesystem' or 'sqlite'"))?;
                let slot = if flag == "--from" {
                    &mut from_backend
                } else {
                    &mut to_backend
                };
                if slot.replace(parsed).is_some() {
                    return Err(format!("{flag} may only be specified once"));
                }
                i += 2;
            }
            "--from-dir" | "--to-dir" => {
                let value = args
                    .get(i + 1)
                    .and_then(|v| v.to_str())
                    .filter(|s| !s.is_empty())
                    .ok_or_else(|| format!("{flag} requires a non-empty path in valid Unicode"))?;
                let abs = std::path::absolute(Path::new(value))
                    .map_err(|_| format!("{flag} must be a valid path"))?;
                let slot = if flag == "--from-dir" {
                    &mut from_dir
                } else {
                    &mut to_dir
                };
                if slot.replace(abs).is_some() {
                    return Err(format!("{flag} may only be specified once"));
                }
                i += 2;
            }
            other => {
                return Err(format!("unknown option '{other}' for copy command"));
            }
        }
    }

    let from_backend = from_backend.ok_or_else(|| "missing required option --from".to_owned())?;
    let from_dir = from_dir.ok_or_else(|| "missing required option --from-dir".to_owned())?;
    let to_backend = to_backend.ok_or_else(|| "missing required option --to".to_owned())?;
    let to_dir = to_dir.ok_or_else(|| "missing required option --to-dir".to_owned())?;

    if from_backend == to_backend && from_dir == to_dir {
        return Err("source and destination must not be the same backend and directory".to_owned());
    }

    Ok(CliCommand::Copy(CopyCommandConfig {
        from_backend,
        from_dir,
        to_backend,
        to_dir,
        workspace_only,
    }))
}

#[cfg(test)]
mod tests {
    use std::ffi::OsString;
    use std::path::PathBuf;

    use super::{CliCommand, CopyCommandConfig, copy_usage_text, parse_cli_args, usage_text};
    use crate::StorageBackendKind;

    fn argv(items: &[&str]) -> Vec<OsString> {
        items.iter().map(OsString::from).collect()
    }

    #[test]
    fn parses_serve_and_help_commands() {
        assert_eq!(parse_cli_args(&[]).unwrap(), CliCommand::Serve);
        assert_eq!(parse_cli_args(&argv(&["-h"])).unwrap(), CliCommand::Help);
        assert_eq!(
            parse_cli_args(&argv(&["--help"])).unwrap(),
            CliCommand::Help
        );
        assert_eq!(
            parse_cli_args(&argv(&["copy", "--help"])).unwrap(),
            CliCommand::CopyHelp
        );
        assert_eq!(
            parse_cli_args(&argv(&["copy", "-h"])).unwrap(),
            CliCommand::CopyHelp
        );
        assert!(usage_text().contains("writer-server copy"));
        assert!(copy_usage_text().contains("--workspace-only"));
    }

    #[test]
    fn rejects_unknown_top_level_arguments() {
        let err = parse_cli_args(&argv(&["serve"])).unwrap_err();
        assert!(err.contains("--help"), "{err}");

        let err = parse_cli_args(&argv(&["--help", "extra"])).unwrap_err();
        assert!(err.contains("--help"), "{err}");
    }

    #[test]
    fn parses_valid_copy_command_and_resolves_paths() {
        let cmd = parse_cli_args(&argv(&[
            "copy",
            "--from",
            "filesystem",
            "--from-dir",
            "/tmp/writer-src",
            "--to",
            "sqlite",
            "--to-dir",
            "/tmp/writer-dst",
            "--workspace-only",
        ]))
        .unwrap();

        assert_eq!(
            cmd,
            CliCommand::Copy(CopyCommandConfig {
                from_backend: StorageBackendKind::Filesystem,
                from_dir: PathBuf::from("/tmp/writer-src"),
                to_backend: StorageBackendKind::Sqlite,
                to_dir: PathBuf::from("/tmp/writer-dst"),
                workspace_only: true,
            })
        );
    }

    #[test]
    fn rejects_missing_duplicate_invalid_and_identical_copy_options() {
        assert!(
            parse_cli_args(&argv(&["copy", "--from", "invalid"]))
                .unwrap_err()
                .contains("--from")
        );
        assert!(
            parse_cli_args(&argv(&["copy", "--from"]))
                .unwrap_err()
                .contains("--from")
        );
        assert!(
            parse_cli_args(&argv(&["copy", "--from-dir", ""]))
                .unwrap_err()
                .contains("--from-dir")
        );
        assert!(
            parse_cli_args(&argv(&[
                "copy",
                "--from",
                "filesystem",
                "--from",
                "sqlite",
                "--from-dir",
                "/tmp/a",
                "--to",
                "sqlite",
                "--to-dir",
                "/tmp/b",
            ]))
            .unwrap_err()
            .contains("specified once")
        );
        assert!(
            parse_cli_args(&argv(&["copy", "--bogus"]))
                .unwrap_err()
                .contains("--bogus")
        );
        assert!(
            parse_cli_args(&argv(&[
                "copy",
                "--from",
                "filesystem",
                "--from-dir",
                "/tmp/a",
                "--to",
                "sqlite",
            ]))
            .unwrap_err()
            .contains("--to-dir")
        );
        assert!(
            parse_cli_args(&argv(&[
                "copy",
                "--from",
                "sqlite",
                "--from-dir",
                "/tmp/same",
                "--to",
                "sqlite",
                "--to-dir",
                "/tmp/same",
            ]))
            .unwrap_err()
            .contains("same backend and directory")
        );
    }

    #[cfg(unix)]
    #[test]
    fn rejects_non_unicode_copy_arguments() {
        use std::os::unix::ffi::OsStringExt;

        let bad = OsString::from_vec(vec![0xff, 0xfe]);
        let err = parse_cli_args(&[OsString::from("copy"), bad]).unwrap_err();
        assert!(err.contains("Unicode"), "{err}");
    }
}
