//! `cnsclockii`: the CNS Clock II's GPS receiver, a Synergy SSR-M8F+ speaking
//! Motorola M12+ binary at 9600 8N1, on the host it is plugged into.
//!
//! Its settings and its antenna's position and cable delay come from a
//! private config kept outside every repository.  Every command that
//! changes the receiver is shown and sent only with `--yes`, and logged.
//! No position is ever printed or logged; only distances between two.

mod commands;
mod config;
mod events;
mod geo;
mod m12;
mod receiver;
mod revision;

use std::path::PathBuf;
use std::process::ExitCode;
use std::time::Duration;

use anyhow::{Context, Result, anyhow, bail};
use clap::{Args, Parser, Subcommand};

use crate::config::{Clock, Config, Named};
use crate::events::Events;
use crate::receiver::Receiver;

const BAUD: u32 = 9600;
/// How long one read of the port waits for bytes.
const PORT_READ_TIMEOUT: Duration = Duration::from_millis(200);

#[derive(Debug, Parser)]
#[command(version = env!("CNSCLOCKII_VERSION"), about = "The CNS Clock II's GPS receiver: check, set and hold it")]
struct Cli {
    /// The private config (default: `$XDG_CONFIG_HOME/cnsclockii/config.toml`, else
    /// `~/.config/cnsclockii/config.toml`).
    #[arg(long, global = true)]
    config: Option<PathBuf>,
    /// The receiver's serial port, in place of the config's.
    #[arg(long, global = true)]
    device: Option<PathBuf>,
    /// The config's `[[clock]]` with this serial number.
    #[arg(long, global = true, conflicts_with = "device")]
    serial: Option<u32>,
    #[command(subcommand)]
    command: Command,
}

#[derive(Debug, Subcommand)]
enum Command {
    /// Every setting against the config, the hold and the antenna's position.
    Check(Pick),
    /// Show the settings and antenna position that differ from the config; with --yes, set and save them.
    Set {
        #[command(flatten)]
        pick: Pick,
        #[command(flatten)]
        send: Send,
        /// First `@@Cf` (set to defaults) and `@@Gb` (the date and time,
        /// from the host); not on an SSR-M8.
        #[arg(long)]
        reset: bool,
    },
    /// The receiver's settings as the config's; `@@Az` split as the config and antenna split it.
    Dump(Pick),
    /// Fix, satellites, antenna, Time RAIM, clock and time, once.
    Status,
    /// A line a second; flags the hold lost, a Time RAIM alarm, an antenna fault.
    Watch {
        /// Stop after this many seconds.
        #[arg(long)]
        seconds: Option<u64>,
    },
    /// The receiver's identity (`@@Cj`).
    Id,
}

/// Which antenna, for the commands that use one.
#[derive(Debug, Args)]
struct Pick {
    /// The config's `[[antenna]]` with this name, in place of the clock's.
    #[arg(long)]
    antenna: Option<String>,
}

impl Command {
    /// The antenna `--antenna` names, if this command takes one.
    fn antenna(&self) -> Option<&str> {
        match self {
            Self::Check(pick) | Self::Set { pick, .. } | Self::Dump(pick) => pick.antenna.as_deref(),
            Self::Status | Self::Watch { .. } | Self::Id => None,
        }
    }
}

#[derive(Debug, Args)]
struct Send {
    /// Send; without it, only show what would be sent.
    #[arg(long)]
    yes: bool,
}

fn main() -> ExitCode {
    match run(Cli::parse()) {
        Ok(true) => ExitCode::SUCCESS,
        Ok(false) => ExitCode::FAILURE,
        Err(error) => {
            eprintln!("cnsclockii: {error:#}");
            ExitCode::from(2)
        }
    }
}

/// The config, required for `check`, `set`, `dump` and `--serial`;
/// otherwise read if there.
fn load_config(cli: &Cli, required: bool) -> Result<Option<Config>> {
    let path = match &cli.config {
        Some(path) => path.clone(),
        None => config::default_path()?,
    };
    if required || cli.config.is_some() || path.exists() { config::load(&path).map(Some) } else { Ok(None) }
}

fn run(cli: Cli) -> Result<bool> {
    let required = cli.serial.is_some()
        || matches!(&cli.command, Command::Check(_) | Command::Set { .. } | Command::Dump(_));
    let config = load_config(&cli, required)?;
    let named = match (&cli.device, cli.serial) {
        (Some(device), _) => Named::Device(device),
        (None, Some(serial)) => Named::Serial(serial),
        (None, None) => Named::Neither,
    };
    let clock = config.as_ref().map(|c| c.clock(named));
    let chosen = || -> Result<&Clock> {
        match &clock {
            Some(Ok(clock)) => Ok(clock),
            Some(Err(error)) => Err(anyhow!("{error:#}")),
            None => bail!("this needs the config"),
        }
    };
    let device = match (&cli.device, &clock) {
        (Some(device), _) => device.clone(),
        (None, None) => bail!("no device: give --device or a config"),
        (None, Some(_)) => chosen()?.device.clone(),
    };
    let events = config.as_ref().and_then(|c| c.events.clone()).map_or_else(Events::none, Events::to_file);
    let port = serialport::new(device.to_string_lossy(), BAUD)
        .timeout(PORT_READ_TIMEOUT)
        .open()
        .with_context(|| format!("opening {}", device.display()))?;
    let mut receiver = Receiver::new(port, events);
    // `--antenna`'s, else the clock's, if one is chosen.
    let antenna = match &config {
        Some(config) => {
            config.antenna_of(cli.command.antenna(), clock.as_ref().and_then(|c| c.as_ref().ok().copied()))?
        }
        None => None,
    };
    let sited = commands::sited(antenna)?;
    let needed = || config.as_ref().context("this needs the config");
    let wanted = || -> Result<config::Wanted> { needed()?.wanted(chosen()?, antenna) };
    match cli.command {
        Command::Check(_) => commands::check(&mut receiver, &wanted()?, sited),
        Command::Set { send, reset, .. } => commands::set(&mut receiver, &wanted()?, sited, send.yes, reset),
        Command::Dump(_) => {
            let settings = &needed()?.settings;
            print!("{}", commands::dump(&mut receiver, chosen()?.internal_delay()?, settings, antenna)?);
            Ok(true)
        }
        Command::Status => commands::status(&mut receiver),
        Command::Watch { seconds } => commands::watch(&mut receiver, seconds),
        Command::Id => {
            println!("{}", receiver.identity()?);
            Ok(true)
        }
    }
}
