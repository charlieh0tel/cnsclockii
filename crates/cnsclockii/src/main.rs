//! `cnsclockii`: the CNS Clock II's GPS receiver, a Synergy SSR-M8F+ speaking
//! Motorola M12+ binary at 9600 8N1, on the host it is plugged into.
//!
//! Its settings come from a private config, its antenna's position and
//! cable delay from a private antennas file, both kept outside every
//! repository.  Every command that
//! changes the receiver is shown and sent only with `--yes`, and logged.
//! No position is ever printed or logged; only distances between two.

mod commands;
mod config;
mod geo;
mod m12;
mod receiver;
mod revision;

use std::path::PathBuf;
use std::process::ExitCode;
use std::time::Duration;

use anyhow::{Context, Result, anyhow, bail, ensure};
use clap::{Args, Parser, Subcommand};
use gps_tools_common::antennas::{self, Antennas, Edited};
use gps_tools_common::events::Events;
use gps_tools_common::geo::{Geodetic, offset_m};

use crate::config::{Clock, Config, Named};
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
    #[command(subcommand)]
    command: Command,
}

#[derive(Debug, Subcommand)]
enum Command {
    #[command(flatten)]
    Receiver(ReceiverCommand),
    /// The antennas file, `$XDG_CONFIG_HOME/gps/antennas.toml`, else
    /// `~/.config/gps/antennas.toml`; touches no receiver.
    #[command(subcommand)]
    Antenna(AntennaCommand),
}

/// The commands run on a receiver.
#[derive(Debug, Subcommand)]
enum ReceiverCommand {
    /// Every setting against the config, the hold and the antenna's position.
    Check {
        #[command(flatten)]
        which: Which,
        #[command(flatten)]
        pick: Pick,
    },
    /// Show the settings and antenna position that differ from the config; with --yes, set and save them.
    Set {
        #[command(flatten)]
        which: Which,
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
    Dump {
        #[command(flatten)]
        which: Which,
        #[command(flatten)]
        pick: Pick,
    },
    /// Fix, satellites, antenna, Time RAIM, clock and time, once.
    Status(Which),
    /// A line a second; flags the hold lost, a Time RAIM alarm, an antenna fault.
    Watch {
        #[command(flatten)]
        which: Which,
        /// Stop after this many seconds.
        #[arg(long)]
        seconds: Option<u64>,
    },
    /// The receiver's identity (`@@Cj`).
    Id(Which),
}

#[derive(Debug, Subcommand)]
enum AntennaCommand {
    /// Write an `[[antenna]]`'s position, and cable delay if given, into the file.
    Set {
        /// The antenna's name: a new `[[antenna]]` if none has it.
        name: String,
        /// Degrees north.
        #[arg(long, allow_negative_numbers = true)]
        latitude: f64,
        /// Degrees east.
        #[arg(long, allow_negative_numbers = true)]
        longitude: f64,
        /// Meters above the WGS 84 ellipsoid, not MSL.
        #[arg(long, allow_negative_numbers = true)]
        height: f64,
        /// Its cable's delay, removed by `@@Az`; left out, it is kept as it was.
        #[arg(long)]
        cable_delay_ns: Option<u32>,
    },
}

/// Which clock, for the commands run on a receiver.
#[derive(Debug, Args)]
struct Which {
    /// The receiver's serial port, in place of the config's.
    #[arg(long)]
    device: Option<PathBuf>,
    /// The config's `[[clock]]` with this serial number.
    #[arg(long, conflicts_with = "device")]
    serial: Option<u32>,
}

/// Which antenna, for the commands that use one.
#[derive(Debug, Args)]
struct Pick {
    /// The antennas file's `[[antenna]]` with this name, in place of the clock's.
    #[arg(long)]
    antenna: Option<String>,
}

impl ReceiverCommand {
    fn which(&self) -> &Which {
        match self {
            Self::Check { which, .. }
            | Self::Set { which, .. }
            | Self::Dump { which, .. }
            | Self::Status(which)
            | Self::Watch { which, .. }
            | Self::Id(which) => which,
        }
    }

    /// The antenna `--antenna` names, if this command takes one.
    fn antenna(&self) -> Option<&str> {
        match self {
            Self::Check { pick, .. } | Self::Set { pick, .. } | Self::Dump { pick, .. } => {
                pick.antenna.as_deref()
            }
            Self::Status(_) | Self::Watch { .. } | Self::Id(_) => None,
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
    if required || cli.config.is_some() || path.exists() {
        config::load(&path, Antennas::load(&antennas::default_path()?)?).map(Some)
    } else {
        Ok(None)
    }
}

/// `antenna set`: the antennas file edited; the position is shown only as
/// how far it moved.
fn antenna_set(name: &str, at: Geodetic, cable_delay_ns: Option<u32>) -> Result<bool> {
    let path = antennas::default_path()?;
    match antennas::set(&path, name, at, cable_delay_ns)? {
        Edited::Added => println!("antenna {name}: added to {}", path.display()),
        Edited::Moved { from, to } => {
            let (horizontal, vertical) = offset_m(to, from);
            println!("antenna {name}: moved {horizontal:.3} m horizontally, {vertical:+.3} m vertically");
        }
    }
    if let Some(delay) = cable_delay_ns {
        println!("antenna {name}: cable delay {delay} ns");
    }
    println!("`set` sends it to the clocks cabled to it");
    Ok(true)
}

fn run(cli: Cli) -> Result<bool> {
    match &cli.command {
        Command::Antenna(AntennaCommand::Set { name, latitude, longitude, height, cable_delay_ns }) => {
            let at =
                Geodetic { latitude_deg: *latitude, longitude_deg: *longitude, ellipsoid_height_m: *height };
            ensure!(cli.config.is_none(), "antenna set writes the antennas file, not --config's");
            antenna_set(name, at, *cable_delay_ns)
        }
        Command::Receiver(command) => on_receiver(&cli, command),
    }
}

fn on_receiver(cli: &Cli, command: &ReceiverCommand) -> Result<bool> {
    let which = command.which();
    let required = which.serial.is_some()
        || matches!(
            command,
            ReceiverCommand::Check { .. } | ReceiverCommand::Set { .. } | ReceiverCommand::Dump { .. }
        );
    let config = load_config(cli, required)?;
    let named = match (&which.device, which.serial) {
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
    let device = match (&which.device, &clock) {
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
            config.antenna_of(command.antenna(), clock.as_ref().and_then(|c| c.as_ref().ok().copied()))?
        }
        None => None,
    };
    let sited = commands::sited(antenna)?;
    let needed = || config.as_ref().context("this needs the config");
    let wanted = || -> Result<config::Wanted> { needed()?.wanted(chosen()?, antenna) };
    match command {
        ReceiverCommand::Check { .. } => commands::check(&mut receiver, &wanted()?, sited),
        ReceiverCommand::Set { send, reset, .. } => {
            commands::set(&mut receiver, &wanted()?, sited, send.yes, *reset)
        }
        ReceiverCommand::Dump { .. } => {
            let settings = &needed()?.settings;
            print!("{}", commands::dump(&mut receiver, chosen()?.internal_delay()?, settings, antenna)?);
            Ok(true)
        }
        ReceiverCommand::Status(_) => commands::status(&mut receiver),
        ReceiverCommand::Watch { seconds, .. } => commands::watch(&mut receiver, *seconds),
        ReceiverCommand::Id(_) => {
            println!("{}", receiver.identity()?);
            Ok(true)
        }
    }
}
