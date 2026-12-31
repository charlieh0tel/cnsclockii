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
use crate::geo::Geodetic;
use crate::receiver::Receiver;

const BAUD: u32 = 9600;
/// How long one read of the port waits for bytes.
const PORT_READ_TIMEOUT: Duration = Duration::from_millis(200);

#[derive(Debug, Parser)]
#[command(version = env!("CNSCLOCKII_VERSION"), about = "The CNS Clock II's GPS receiver: check, set and hold it")]
struct Cli {
    /// The private config (default: `$XDG_CONFIG_HOME/bench/cnsclockii.toml`, else
    /// `~/.config/bench/cnsclockii.toml`).
    #[arg(long, global = true)]
    config: Option<PathBuf>,
    /// The receiver's serial port, in place of the config's.
    #[arg(long, global = true)]
    device: Option<PathBuf>,
    /// The config's `[[clock]]` with this serial number.
    #[arg(long, global = true, conflicts_with = "device")]
    serial: Option<u32>,
    /// The config's `[[antenna]]` with this name, in place of the clock's.
    #[arg(long, global = true)]
    antenna: Option<String>,
    #[command(subcommand)]
    command: Command,
}

#[derive(Debug, Subcommand)]
enum Command {
    /// Every setting against the config, the hold and the antenna's position.
    Check,
    /// Show the settings and antenna position that differ from the config; with --yes, set and save them.
    Set {
        #[command(flatten)]
        send: Send,
        /// First `@@Cf` (set to defaults) and `@@Gb` (the date and time,
        /// from the host); not on an SSR-M8.
        #[arg(long)]
        reset: bool,
    },
    /// The receiver's settings as the config's; `@@Az` split as the config and antenna split it.
    Dump,
    /// Save every setting to the receiver's nonvolatile memory (`@@Sm`).
    Save(Send),
    /// The hold position.
    #[command(subcommand)]
    Position(PositionCommand),
    /// Start an auto-survey (`@@Gd` 3), which ends in position hold.
    Survey {
        #[command(flatten)]
        send: Send,
        /// Follow it to the hold, then save.
        #[arg(long)]
        wait: bool,
    },
    /// Fix, satellites, antenna, Time RAIM, clock and time, once.
    Status,
    /// A line a second; flags the hold lost, a Time RAIM alarm, an antenna fault.
    Watch {
        /// Stop after this many seconds.
        #[arg(long)]
        count: Option<u64>,
    },
    /// The receiver's identity (`@@Cj`).
    Id,
}

#[derive(Debug, Subcommand)]
enum PositionCommand {
    /// Distances between `@@As`, the held position and the antenna's.
    Show,
    /// Hold at a position from the command line or the antenna's.
    Set {
        #[command(flatten)]
        source: PositionSource,
        #[command(flatten)]
        send: Send,
    },
}

#[derive(Debug, Args)]
#[group(required = true, multiple = true)]
struct PositionSource {
    /// Degrees north.
    #[arg(long, requires_all = ["longitude", "height"], conflicts_with = "from_config", allow_negative_numbers = true)]
    latitude: Option<f64>,
    /// Degrees east.
    #[arg(long, requires_all = ["latitude", "height"], allow_negative_numbers = true)]
    longitude: Option<f64>,
    /// Meters above the WGS 84 ellipsoid.
    #[arg(long, requires_all = ["latitude", "longitude"], allow_negative_numbers = true)]
    height: Option<f64>,
    /// The antenna's position: `--antenna`'s, else the clock's.
    #[arg(long)]
    from_config: bool,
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

/// The config, required for `check`, `set`, `dump`, `position set --from-config`,
/// `--serial` and `--antenna`; otherwise read if there.
fn load_config(cli: &Cli, required: bool) -> Result<Option<Config>> {
    let path = match &cli.config {
        Some(path) => path.clone(),
        None => config::default_path()?,
    };
    if required || cli.config.is_some() || path.exists() { config::load(&path).map(Some) } else { Ok(None) }
}

fn run(cli: Cli) -> Result<bool> {
    let required = cli.serial.is_some()
        || cli.antenna.is_some()
        || matches!(
            &cli.command,
            Command::Check
                | Command::Set { .. }
                | Command::Dump
                | Command::Position(PositionCommand::Set {
                    source: PositionSource { from_config: true, .. },
                    ..
                })
        );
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
        Some(config) => config
            .antenna_of(cli.antenna.as_deref(), clock.as_ref().and_then(|c| c.as_ref().ok().copied()))?,
        None => None,
    };
    let sited = commands::sited(antenna)?;
    let needed = || config.as_ref().context("this needs the config");
    let wanted = || -> Result<config::Wanted> { needed()?.wanted(chosen()?, antenna) };
    match cli.command {
        Command::Check => commands::check(&mut receiver, &wanted()?, sited),
        Command::Set { send, reset } => commands::set(&mut receiver, &wanted()?, sited, send.yes, reset),
        Command::Dump => {
            let settings = &needed()?.settings;
            print!("{}", commands::dump(&mut receiver, chosen()?.internal_delay()?, settings, antenna)?);
            Ok(true)
        }
        Command::Save(send) => {
            if send.yes {
                commands::save(&mut receiver)
            } else {
                println!("would send @@Sm 1; --yes sends it");
                Ok(true)
            }
        }
        Command::Position(PositionCommand::Show) => {
            commands::position_show(&mut receiver, sited).map(|()| true)
        }
        Command::Position(PositionCommand::Set { source, send }) => {
            let position = match source {
                PositionSource { from_config: true, .. } => {
                    sited.context("no antenna: give --antenna or a [[clock]]'s antenna")?.position
                }
                PositionSource {
                    latitude: Some(latitude_deg),
                    longitude: Some(longitude_deg),
                    height: Some(ellipsoid_height_m),
                    ..
                } => Geodetic { latitude_deg, longitude_deg, ellipsoid_height_m }.to_position()?,
                PositionSource { .. } => {
                    bail!("give --latitude, --longitude and --height, or --from-config")
                }
            };
            commands::position_set(&mut receiver, position, send.yes)
        }
        Command::Survey { send, wait } => commands::survey(&mut receiver, send.yes, wait),
        Command::Status => commands::status(&mut receiver),
        Command::Watch { count } => commands::watch(&mut receiver, count),
        Command::Id => {
            println!("{}", receiver.identity()?);
            Ok(true)
        }
    }
}
