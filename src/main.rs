#![allow(dead_code)]
mod config;
mod daemon;
mod diag;
mod dns;
mod entry;
mod install;
mod journal;
mod routes;
mod sys;
mod txn;

use config::{EditAction, Mode, Paths, Provider};
use std::process::{Command, ExitCode};

const USAGE: &str = "vpn-split status | info | doctor
vpn-split add|remove <domain|*.domain|URL|IPv4|CIDR> ... | list
vpn-split config [manual|scutil SERVICE|hooks START_PATH STOP_PATH]
vpn-split connect | disconnect | mode [split|full]
vpn-split check DOMAIN | health | speedtest [direct|vpn] | routing-plan
vpn-split install [--routing] | uninstall [--routing]";

/// A failed command: message for stderr (may be empty) and exit status.
pub struct Failure(pub String, pub u8);

impl From<String> for Failure {
    fn from(msg: String) -> Self {
        Failure(msg, 1)
    }
}

impl From<&str> for Failure {
    fn from(msg: &str) -> Self {
        Failure(msg.into(), 1)
    }
}

type CmdResult = Result<(), Failure>;

fn euid() -> u32 {
    // SAFETY: geteuid has no preconditions.
    unsafe { libc::geteuid() }
}

fn print_lines(lines: &[String]) {
    for line in lines {
        println!("{line}");
    }
}

fn cmd_mode(p: &Paths, args: &[String]) -> CmdResult {
    match args {
        [] => println!("{}", config::mode(p)?.as_str()),
        [m] if m == "split" => config::set_mode(p, Mode::Split)?,
        [m] if m == "full" => config::set_mode(p, Mode::Full)?,
        _ => return Err("mode [split|full]".into()),
    }
    Ok(())
}

fn cmd_config(p: &Paths, args: &[String]) -> CmdResult {
    if args.is_empty() {
        print!("{}", config::show_provider(p));
        return Ok(());
    }
    Ok(config::write_provider(p, args)?)
}

fn provider_action(p: &Paths, start: bool) -> CmdResult {
    if p.is_root {
        return Err("VPN 連線操作必須以一般使用者執行".into());
    }
    let status = match config::provider(p)? {
        Provider::Manual => return Err("請在 VPN 客戶端操作連線，或先設定 scutil / hooks".into()),
        Provider::Scutil(service) => {
            let action = if start { "start" } else { "stop" };
            Command::new("scutil")
                .args(["--nc", action, &service])
                .status()
        }
        Provider::Hooks { start: s, stop } => Command::new(if start { s } else { stop }).status(),
    };
    match status {
        Ok(s) if s.success() => Ok(()),
        Ok(s) => Err(Failure(
            String::new(),
            s.code().unwrap_or(1).clamp(1, 255) as u8,
        )),
        Err(e) => Err(format!("無法執行 VPN 操作：{e}").into()),
    }
}

pub fn cmd_routing_plan(sys: &dyn sys::Sys, p: &Paths) -> CmdResult {
    let hop = routes::tunnel(sys, journal::journaled_hop(p))
        .map_err(|_| "未偵測到支援的互補 /1 point-to-point utun VPN")?;
    println!(
        "tunnel={} {}\nmode={}",
        hop.gw,
        hop.iface,
        config::mode(p)?.as_str()
    );
    let entries = config::entries(p)?;
    print_lines(&txn::build_targets(sys, &entries)?);
    print_lines(&journal::learned_targets(p, &entries));
    Ok(())
}

fn run(args: &[String]) -> CmdResult {
    let p = Paths::from_env(euid());
    let cmd = args.first().map(String::as_str).unwrap_or("help");
    let rest = args.get(1..).unwrap_or(&[]);
    match cmd {
        "help" | "-h" | "--help" => println!("{USAGE}"),
        "version" | "--version" | "-V" => println!("vpn-split {}", env!("CARGO_PKG_VERSION")),
        "list" | "ls" => print_lines(&config::entries(&p)?),
        "add" => print_lines(&config::edit(&p, EditAction::Add, rest)?),
        "remove" | "rm" => print_lines(&config::edit(&p, EditAction::Remove, rest)?),
        "install" | "uninstall" => match rest {
            [arg] if arg == "-h" || arg == "--help" => {
                println!("Usage: vpn-split {cmd} [--routing]")
            }
            [] => install::run(&p, &sys::RealSys, cmd == "uninstall", false)?,
            [arg] if arg == "--routing" => {
                install::run(&p, &sys::RealSys, cmd == "uninstall", true)?
            }
            _ => {
                eprintln!("Usage: vpn-split {cmd} [--routing]");
                return Err(Failure(String::new(), 2));
            }
        },
        "config" => cmd_config(&p, rest)?,
        "mode" => cmd_mode(&p, rest)?,
        "connect" => provider_action(&p, true)?,
        "disconnect" => provider_action(&p, false)?,
        "info" => print!("{}", diag::info(&sys::RealSys, &p)?),
        "status" => print!("{}", diag::render_status(&diag::info(&sys::RealSys, &p)?)),
        "doctor" => diag::doctor(&sys::RealSys, &p)?,
        "check" => {
            if rest.len() != 1 {
                return Err(Failure(String::new(), 1));
            }
            diag::check(&sys::RealSys, &rest[0])?;
        }
        "health" => diag::health(&sys::RealSys, &p)?,
        "speedtest" => diag::speedtest(&sys::RealSys, &p, rest)?,
        "routing-plan" => cmd_routing_plan(&sys::RealSys, &p)?,
        "daemon" => daemon::run(&sys::RealSys, p)?,
        "restore" => daemon::restore(&sys::RealSys, &p)?,
        _ => {
            eprintln!("{USAGE}");
            return Err(Failure(String::new(), 2));
        }
    }
    Ok(())
}

fn main() -> ExitCode {
    if euid() == 0 {
        std::env::set_var("PATH", "/usr/bin:/bin:/usr/sbin:/sbin");
    }
    let args: Vec<String> = std::env::args().skip(1).collect();
    match run(&args) {
        Ok(()) => ExitCode::SUCCESS,
        Err(Failure(msg, code)) => {
            if !msg.is_empty() {
                eprintln!("vpn-split: {msg}");
            }
            ExitCode::from(code)
        }
    }
}
