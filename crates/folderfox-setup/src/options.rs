//! Install options and the command line.

/// Environment the defaults depend on (folders of the running system).
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Env {
    /// `%LOCALAPPDATA%`.
    pub local_appdata: Option<String>,
    /// `%ProgramFiles%`.
    pub program_files: Option<String>,
}

impl Env {
    pub fn from_process() -> Env {
        let get = |k: &str| std::env::var(k).ok().filter(|v| !v.is_empty());
        Env { local_appdata: get("LOCALAPPDATA"), program_files: get("ProgramFiles") }
    }
}

/// Joins Windows path parts with backslashes (the plan is built as strings so
/// it can be tested anywhere).
pub fn join_win(dir: &str, name: &str) -> String {
    format!("{}\\{}", dir.trim_end_matches(['\\', '/']), name)
}

/// An install found on this computer (ours or the old Inno one).
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Existing {
    pub dir: String,
    pub all_users: bool,
    pub version: Option<String>,
    pub start_menu: bool,
    pub desktop: bool,
    pub open_in: bool,
}

impl Options {
    /// Options prefilled from an existing install (folder, mode and the extras it has).
    pub fn from_existing(e: &Existing, env: &Env) -> Options {
        let mut o = Options::defaults(env);
        o.dir = e.dir.clone();
        o.all_users = e.all_users;
        o.start_menu = e.start_menu;
        o.desktop = e.desktop;
        o.open_in = e.open_in;
        o
    }
}

/// What the user can choose.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Options {
    pub dir: String,
    pub all_users: bool,
    pub start_menu: bool,
    pub desktop: bool,
    pub open_in: bool,
    pub default_fm: bool,
    pub libmpv: bool,
}

impl Options {
    /// The default folder of a mode.
    pub fn default_dir(all_users: bool, env: &Env) -> String {
        if all_users {
            join_win(env.program_files.as_deref().unwrap_or(r"C:\Program Files"), "FolderFox")
        } else {
            let base = env.local_appdata.clone().unwrap_or_else(|| r"C:\Users\Public\AppData\Local".into());
            join_win(&join_win(&base, "Programs"), "FolderFox")
        }
    }

    /// Defaults, same as the old Inno installer: per user, Start menu shortcut only.
    pub fn defaults(env: &Env) -> Options {
        Options {
            dir: Self::default_dir(false, env),
            all_users: false,
            start_menu: true,
            desktop: false,
            open_in: false,
            default_fm: false,
            libmpv: false,
        }
    }

    /// Switches the mode; the folder follows only while it is still the default of the other mode.
    pub fn set_all_users(&mut self, on: bool, env: &Env) {
        if self.all_users == on {
            return;
        }
        if self.dir.eq_ignore_ascii_case(&Self::default_dir(self.all_users, env)) {
            self.dir = Self::default_dir(on, env);
        }
        self.all_users = on;
    }

    /// Applies the explicit flags of the command line (flags that are absent change nothing).
    pub fn apply_cli(&mut self, cli: &Cli, env: &Env) {
        if let Some(on) = cli.all_users {
            self.set_all_users(on, env);
        }
        if let Some(d) = &cli.dir {
            self.dir = d.clone();
        }
        if let Some(v) = cli.start_menu {
            self.start_menu = v;
        }
        if let Some(v) = cli.desktop {
            self.desktop = v;
        }
        if let Some(v) = cli.open_in {
            self.open_in = v;
        }
        if let Some(v) = cli.default_fm {
            self.default_fm = v;
        }
        if let Some(v) = cli.libmpv {
            self.libmpv = v;
        }
    }

    /// Exactly the options of `cli`, over the defaults (the elevated helper: nothing is
    /// inherited from an existing install, so an unchecked box stays unchecked).
    pub fn from_cli_exact(cli: &Cli, env: &Env) -> Result<Options, String> {
        if cli.dir.is_none() {
            return Err("--dir is required".into());
        }
        let mut o = Options::defaults(env);
        o.apply_cli(cli, env);
        Ok(o)
    }

    /// Arguments that reproduce these options in a child process: a complete explicit set.
    pub fn to_args(&self) -> Vec<String> {
        let b = |on: bool| if on { "1" } else { "0" };
        vec![
            "--dir".to_string(),
            self.dir.clone(),
            format!("--all-users={}", b(self.all_users)),
            format!("--start-menu={}", b(self.start_menu)),
            format!("--desktop-shortcut={}", b(self.desktop)),
            format!("--open-in={}", b(self.open_in)),
            format!("--default-fm={}", b(self.default_fm)),
            format!("--libmpv={}", b(self.libmpv)),
        ]
    }
}

/// Parsed command line.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Cli {
    pub uninstall: bool,
    pub silent: bool,
    pub help: bool,
    pub dir: Option<String>,
    /// Switches: `None` = not given, a bare flag = `Some(true)`, `--flag=0` = `Some(false)`.
    pub all_users: Option<bool>,
    pub start_menu: Option<bool>,
    pub desktop: Option<bool>,
    pub open_in: Option<bool>,
    pub default_fm: Option<bool>,
    pub libmpv: Option<bool>,
    /// Uninstall: also delete the settings folder.
    pub remove_settings: bool,
    /// Internal: elevated helper; per-user steps are left to the parent process.
    pub elevated_child: bool,
    /// Internal: the uninstaller is running from a temporary copy of itself.
    pub from_copy: bool,
}

/// A switch value: `1/0`, `true/false`, `yes/no`, `on/off`; no value = on.
fn parse_switch(name: &str, v: Option<&str>) -> Result<bool, String> {
    match v.map(str::to_ascii_lowercase).as_deref() {
        None | Some("1" | "true" | "yes" | "on") => Ok(true),
        Some("0" | "false" | "no" | "off") => Ok(false),
        Some(other) => Err(format!("{name}: expected 1 or 0, got \"{other}\"")),
    }
}

impl Cli {
    pub fn all_users_on(&self) -> bool {
        self.all_users == Some(true)
    }

    /// Parses `args` (without the program name).
    pub fn parse<I: IntoIterator<Item = String>>(args: I) -> Result<Cli, String> {
        let mut cli = Cli::default();
        let mut it = args.into_iter();
        while let Some(arg) = it.next() {
            let (name, inline) = match arg.split_once('=') {
                Some((n, v)) if n.starts_with("--") => (n.to_string(), Some(v.to_string())),
                _ => (arg.clone(), None),
            };
            match name.as_str() {
                "--silent" | "/S" | "/s" => cli.silent = true,
                "--uninstall" => cli.uninstall = true,
                "--all-users" => cli.all_users = Some(parse_switch(&name, inline.as_deref())?),
                "--start-menu" => cli.start_menu = Some(parse_switch(&name, inline.as_deref())?),
                // Old spelling; `--no-start-menu=0` would be a double negative, so it is a bare flag only.
                "--no-start-menu" if inline.is_none() => cli.start_menu = Some(false),
                "--desktop-shortcut" => cli.desktop = Some(parse_switch(&name, inline.as_deref())?),
                "--open-in" => cli.open_in = Some(parse_switch(&name, inline.as_deref())?),
                "--default-fm" => cli.default_fm = Some(parse_switch(&name, inline.as_deref())?),
                "--libmpv" => cli.libmpv = Some(parse_switch(&name, inline.as_deref())?),
                "--remove-settings" => cli.remove_settings = true,
                "--elevated-child" => cli.elevated_child = true,
                "--from-copy" => cli.from_copy = true,
                "--help" | "-h" | "/?" => cli.help = true,
                "--dir" => {
                    let v = inline.or_else(|| it.next()).filter(|v| !v.is_empty());
                    cli.dir = Some(v.ok_or("--dir needs a folder")?);
                }
                other => return Err(format!("unknown argument: {other}")),
            }
        }
        Ok(cli)
    }
}

pub const USAGE: &str = "\
folderfox-setup [options]

  (no options)         open the installer window
  --silent             install without a window (previous options of an existing install,
                       else the defaults); the exit code is 0 on success
  --uninstall          open the uninstaller (add --silent for no window)
  --dir <folder>       install folder
  --all-users[=0|1]    install for all users (asks for administrator rights;
                       the folder must be inside Program Files)
  --start-menu[=0|1]   Start menu shortcut (--no-start-menu = off)
  --desktop-shortcut[=0|1]   desktop shortcut
  --open-in[=0|1]      \"Open in FolderFox\" in the Explorer menus
  --default-fm[=0|1]   make FolderFox the default file manager
  --libmpv[=0|1]       include libmpv (when the installer carries it)
  --remove-settings    uninstall: also delete the settings folder
  --help               this text
";

#[cfg(test)]
mod tests {
    use super::*;

    fn cli(args: &[&str]) -> Result<Cli, String> {
        Cli::parse(args.iter().map(|s| s.to_string()))
    }

    fn env() -> Env {
        Env { local_appdata: Some(r"C:\Users\u\AppData\Local".into()), program_files: Some(r"C:\Program Files".into()) }
    }

    #[test]
    fn parses_flags_and_dir() {
        let c = cli(&["--silent", "--dir", r"D:\Apps\FolderFox", "--all-users", "--open-in"]).unwrap();
        assert!(c.silent && c.all_users_on() && c.open_in == Some(true) && !c.uninstall);
        assert_eq!(c.dir.as_deref(), Some(r"D:\Apps\FolderFox"));
        assert_eq!(cli(&["--dir=E:\\F"]).unwrap().dir.as_deref(), Some("E:\\F"));
        assert!(cli(&["--uninstall", "--silent"]).unwrap().uninstall);
    }

    #[test]
    fn rejects_unknown_and_incomplete() {
        assert!(cli(&["--bogus"]).is_err());
        assert!(cli(&["--dir"]).is_err());
        assert!(cli(&[]).unwrap() == Cli::default());
    }

    #[test]
    fn defaults_match_the_old_installer() {
        let o = Options::defaults(&env());
        assert_eq!(o.dir, r"C:\Users\u\AppData\Local\Programs\FolderFox");
        assert!(!o.all_users && o.start_menu && !o.desktop && !o.open_in && !o.default_fm && !o.libmpv);
    }

    #[test]
    fn all_users_moves_only_a_default_folder() {
        let mut o = Options::defaults(&env());
        o.set_all_users(true, &env());
        assert_eq!(o.dir, r"C:\Program Files\FolderFox");
        o.set_all_users(false, &env());
        assert_eq!(o.dir, r"C:\Users\u\AppData\Local\Programs\FolderFox");
        o.dir = r"D:\Mine".into();
        o.set_all_users(true, &env());
        assert_eq!(o.dir, r"D:\Mine");
    }

    #[test]
    fn cli_overrides_options() {
        let mut o = Options::defaults(&env());
        o.apply_cli(&cli(&["--all-users", "--desktop-shortcut", "--no-start-menu", "--libmpv"]).unwrap(), &env());
        assert!(o.all_users && o.desktop && !o.start_menu && o.libmpv);
        assert_eq!(o.dir, r"C:\Program Files\FolderFox");
        // Explicit off switches turn options off, absent ones change nothing.
        let mut o = Options { desktop: true, open_in: true, ..Options::defaults(&env()) };
        o.apply_cli(&cli(&["--desktop-shortcut=0", "--start-menu=0"]).unwrap(), &env());
        assert!(!o.desktop && !o.start_menu && o.open_in);
        o.apply_cli(&cli(&["--start-menu"]).unwrap(), &env());
        assert!(o.start_menu);
    }

    #[test]
    fn switch_values() {
        assert_eq!(cli(&["--open-in=off"]).unwrap().open_in, Some(false));
        assert_eq!(cli(&["--open-in=TRUE"]).unwrap().open_in, Some(true));
        assert!(cli(&["--open-in=maybe"]).is_err());
        assert!(cli(&["--no-start-menu=0"]).is_err());
        assert_eq!(cli(&["--no-start-menu"]).unwrap().start_menu, Some(false));
    }

    #[test]
    fn to_args_round_trips_for_every_combination() {
        for bits in 0..64u32 {
            let on = |i: u32| bits & (1 << i) != 0;
            for dir in [r"D:\My Apps\FolderFox", r"C:\Program Files\FolderFox\", r"E:\a=b\--x"] {
                let o = Options {
                    dir: dir.into(),
                    all_users: on(0),
                    start_menu: on(1),
                    desktop: on(2),
                    open_in: on(3),
                    default_fm: on(4),
                    libmpv: on(5),
                };
                let args = o.to_args();
                let parsed = cli(&args.iter().map(String::as_str).collect::<Vec<_>>()).unwrap();
                assert_eq!(Options::from_cli_exact(&parsed, &env()).unwrap(), o, "{args:?}");
                // The helper does not inherit anything from an existing install.
                let mut inherited = Options::from_existing(
                    &Existing { dir: r"X:\Old".into(), all_users: true, start_menu: true, desktop: true, open_in: true, version: None },
                    &env(),
                );
                inherited.apply_cli(&parsed, &env());
                assert_eq!(inherited, o, "{args:?}");
            }
        }
    }

    #[test]
    fn exact_options_need_a_dir() {
        assert!(Options::from_cli_exact(&Cli::default(), &env()).is_err());
    }

    #[test]
    fn existing_install_prefills_options() {
        let e = Existing {
            dir: r"D:\F".into(),
            all_users: true,
            version: Some("1".into()),
            start_menu: false,
            desktop: true,
            open_in: true,
        };
        let o = Options::from_existing(&e, &env());
        assert_eq!(o.dir, r"D:\F");
        assert!(o.all_users && !o.start_menu && o.desktop && o.open_in && !o.default_fm);
    }

    #[test]
    fn join_win_trims_separators() {
        assert_eq!(join_win(r"C:\A\", "b.exe"), r"C:\A\b.exe");
        assert_eq!(join_win("C:/A", "b"), r"C:/A\b");
    }
}
