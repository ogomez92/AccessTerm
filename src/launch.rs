//! What the command line asks of a launch: where the first terminal starts, a command to run
//! in it, and which shell. So AccessTerm can be started on a folder from anywhere -- a
//! shortcut, the Run dialog, another terminal, a folder or file dropped on accessterm.exe, or
//! Explorer's "Open with".
//!
//! ```text
//! accessterm [folder or file] [options]
//!   -d, --dir <folder>     start in this folder (a file means its folder)
//!   -c, --command <text>   run this command once the shell is ready
//!   -s, --shell <shell>    pwsh, powershell, cmd, wsl, or a command line, for this launch
//!   -- <command words>     the rest of the line is the command
//!   -h, --help             this help
//!   -v, --version          the version
//! ```

use std::path::{Path, PathBuf};

/// The first terminal of this launch. Tabs and windows opened later start as usual.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct Launch {
    pub dir: Option<PathBuf>,
    pub command: Option<String>,
    pub shell: Option<String>,
}

#[derive(Debug, PartialEq)]
pub enum Parsed {
    Run(Launch),
    Help,
    Version,
}

#[cfg(target_os = "macos")]
pub const USAGE: &str = "\
Usage: accessterm [folder or file] [options]

  folder or file        Start in this folder. A file means the folder it is in.
  -d, --dir <folder>    The same, as an option.
  -c, --command <text>  Run this command once the shell is ready.
  -s, --shell <shell>   zsh, bash, fish, or a command line of your own,
                        for this launch only.
  -- <command words>    Everything after -- is the command to run.
  -h, --help            Show this help.
  -v, --version         Show the version.

Examples:
  accessterm .
  accessterm ~/Projects/site -c \"npm run dev\"
  accessterm --shell bash --dir ~/Downloads
  accessterm ~/Repos/app -- git status";

#[cfg(windows)]
pub const USAGE: &str = "\
Usage: accessterm [folder or file] [options]

  folder or file        Start in this folder. A file means the folder it is in.
  -d, --dir <folder>    The same, as an option.
  -c, --command <text>  Run this command once the shell is ready.
  -s, --shell <shell>   pwsh, powershell, cmd, wsl, or a command line of your own,
                        for this launch only.
  -- <command words>    Everything after -- is the command to run.
  -h, --help            Show this help.
  -v, --version         Show the version.

Examples:
  accessterm .
  accessterm C:\\Projects\\site -c \"npm run dev\"
  accessterm --shell cmd --dir %USERPROFILE%\\Downloads
  accessterm C:\\Repos\\app -- git status";

/// Reads the arguments after the program's name. Paths are resolved against `cwd`, the
/// folder AccessTerm was started from.
pub fn parse(args: &[String], cwd: &Path) -> Result<Parsed, String> {
    let mut launch = Launch::default();
    let mut index = 0;
    let value = |index: &mut usize, flag: &str| -> Result<String, String> {
        *index += 1;
        args.get(*index).cloned().ok_or_else(|| format!("{flag} needs a value."))
    };
    while index < args.len() {
        let arg = args[index].as_str();
        match arg {
            "-h" | "--help" | "/?" => return Ok(Parsed::Help),
            "-v" | "--version" => return Ok(Parsed::Version),
            "-d" | "--dir" | "--cwd" | "--directory" => {
                let dir = value(&mut index, arg)?;
                launch.dir = Some(folder(&dir, cwd)?);
            }
            "-c" | "-e" | "--command" => launch.command = Some(value(&mut index, arg)?),
            "-s" | "--shell" => launch.shell = Some(value(&mut index, arg)?),
            "--" => {
                let rest = args[index + 1..].join(" ");
                if !rest.trim().is_empty() {
                    launch.command = Some(rest);
                }
                break;
            }
            _ if arg.starts_with("--") && arg.contains('=') => {
                // --dir=C:\x, --command=..., --shell=...
                let (flag, rest) = arg.split_once('=').unwrap();
                let mut expanded: Vec<String> = args[..index].to_vec();
                expanded.push(flag.to_string());
                expanded.push(rest.to_string());
                expanded.extend_from_slice(&args[index + 1..]);
                return parse(&expanded, cwd);
            }
            _ if arg.starts_with('-') && arg.len() > 1 => return Err(format!("Unknown option {arg}.")),
            _ => {
                if launch.dir.is_some() {
                    return Err(format!("Only one folder can be given, and {arg} is a second one."));
                }
                launch.dir = Some(folder(arg, cwd)?);
            }
        }
        index += 1;
    }
    Ok(Parsed::Run(launch))
}

/// The folder an argument names: itself, or the folder of a file. Relative to `cwd`.
/// Explorer passes a drive root as `C:"` (a quoted `C:\"` read back), which is put right.
fn folder(arg: &str, cwd: &Path) -> Result<PathBuf, String> {
    let trimmed = arg.trim().trim_end_matches('"').trim_start_matches('"');
    let trimmed = if trimmed.len() == 2 && trimmed.ends_with(':') { format!("{trimmed}\\") } else { trimmed.to_string() };
    let expanded = expand_env(&trimmed);
    let path = Path::new(&expanded);
    let path = if path.is_absolute() { path.to_path_buf() } else { cwd.join(path) };
    let meta = std::fs::metadata(&path).map_err(|_| format!("There is no folder or file {}.", path.display()))?;
    let dir = if meta.is_dir() { path } else { path.parent().map(Path::to_path_buf).unwrap_or(path) };
    // Tidy up ".", ".." and the like, without the \\?\ prefix canonicalize adds.
    let dir = std::fs::canonicalize(&dir).unwrap_or(dir);
    let text = dir.to_string_lossy();
    Ok(PathBuf::from(text.strip_prefix(r"\\?\").unwrap_or(&text).to_string()))
}

/// %NAME% expanded from the environment, as cmd would: shortcuts and the Run dialog pass
/// them along as typed. An unknown one is left as it is.
fn expand_env(text: &str) -> String {
    let mut out = String::new();
    let mut rest = text;
    while let Some(start) = rest.find('%') {
        out.push_str(&rest[..start]);
        let after = &rest[start + 1..];
        match after.find('%') {
            Some(end) => {
                let name = &after[..end];
                match std::env::var(name).ok().filter(|_| !name.is_empty()) {
                    Some(value) => out.push_str(&value),
                    None => out.push_str(&rest[start..start + end + 2]),
                }
                rest = &after[end + 1..];
            }
            None => {
                out.push_str(&rest[start..]);
                rest = "";
            }
        }
    }
    out.push_str(rest);
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    fn run(args: &[&str], cwd: &Path) -> Result<Launch, String> {
        let args: Vec<String> = args.iter().map(|s| s.to_string()).collect();
        match parse(&args, cwd)? {
            Parsed::Run(launch) => Ok(launch),
            other => panic!("not a run: {other:?}"),
        }
    }

    #[test]
    fn folders_files_commands_and_shells() {
        let temp = std::env::temp_dir().join(format!("accessterm-launch-{}", std::process::id()));
        let sub = temp.join("sub dir");
        std::fs::create_dir_all(&sub).unwrap();
        std::fs::write(sub.join("notes.txt"), b"x").unwrap();
        let canon = |p: &Path| {
            let c = std::fs::canonicalize(p).unwrap().to_string_lossy().into_owned();
            PathBuf::from(c.strip_prefix(r"\\?\").unwrap_or(&c).to_string())
        };

        assert_eq!(run(&[], &temp).unwrap(), Launch::default());
        assert_eq!(run(&["sub dir"], &temp).unwrap().dir, Some(canon(&sub)));
        assert_eq!(run(&["."], &sub).unwrap().dir, Some(canon(&sub)));
        // A file means its folder.
        assert_eq!(run(&[sub.join("notes.txt").to_str().unwrap()], &temp).unwrap().dir, Some(canon(&sub)));
        // Explorer's quoting of a folder ending in a backslash.
        let quoted = format!("{}\"", sub.display());
        assert_eq!(run(&[&quoted], &temp).unwrap().dir, Some(canon(&sub)));

        let launch = run(&["--dir", "sub dir", "-c", "git status", "--shell", "cmd"], &temp).unwrap();
        assert_eq!(launch, Launch { dir: Some(canon(&sub)), command: Some("git status".into()), shell: Some("cmd".into()) });
        assert_eq!(run(&["--dir=sub dir"], &temp).unwrap().dir, Some(canon(&sub)));
        assert_eq!(run(&["sub dir", "--", "npm", "run", "dev"], &temp).unwrap().command.as_deref(), Some("npm run dev"));

        assert!(run(&["nowhere-at-all"], &temp).unwrap_err().contains("no folder or file"));
        assert!(run(&["--frobnicate"], &temp).unwrap_err().contains("Unknown option"));
        assert!(run(&["-c"], &temp).unwrap_err().contains("needs a value"));
        assert!(run(&["sub dir", "."], &temp).unwrap_err().contains("Only one folder"));
        assert_eq!(parse(&["--help".to_string()], &temp), Ok(Parsed::Help));
        assert_eq!(parse(&["/?".to_string()], &temp), Ok(Parsed::Help));
        let _ = std::fs::remove_dir_all(&temp);
    }

    #[test]
    fn environment_variables_expand() {
        let path = std::env::var("PATH").unwrap();
        assert_eq!(expand_env("%PATH%\\x"), format!("{path}\\x"));
        assert_eq!(expand_env("100%"), "100%");
        assert_eq!(expand_env("%NOT_A_REAL_VARIABLE_XYZ%"), "%NOT_A_REAL_VARIABLE_XYZ%");
    }
}
