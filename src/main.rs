#![allow(dead_code)]
mod config;
mod daemon;
mod diag;
mod dns;
mod entry;
mod error;
mod install;
mod journal;
mod routes;
mod sys;
mod transfer;
mod transfer_ui;
mod txn;
mod ui;
mod update;

use config::{EditAction, Mode, Paths, Provider};
use error::{CmdResult, Failure};
use std::process::{Command, ExitCode};

const USAGE: &str = "vpn-split status | info | doctor
vpn-split add|remove <domain|*.domain|URL|IPv4|CIDR> ... | list
vpn-split config [manual|scutil SERVICE|hooks START_PATH STOP_PATH]
vpn-split connect | disconnect | mode [split|full]
vpn-split check DOMAIN | health | speedtest [direct|vpn] | routing-plan
vpn-split install [--routing] | uninstall [--routing]
vpn-split update render|check|install|recover";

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
        "info" => print!("{}", diag::render_info(&diag::collect(&sys::RealSys, &p)?)),
        "status" => print!(
            "{}",
            diag::render_status(&diag::collect(&sys::RealSys, &p)?)
        ),
        "doctor" => diag::doctor(&sys::RealSys, &p)?,
        "check" => {
            if rest.len() != 1 {
                return Err(Failure(String::new(), 1));
            }
            diag::check(&sys::RealSys, &rest[0])?;
        }
        "health" => diag::health(&sys::RealSys, &p)?,
        "speedtest" => diag::speedtest(&sys::RealSys, &p, rest)?,
        "update" => update::run(&p, rest)?,
        "__update-worker" => update::worker(&p, rest)?,
        "__update-root" => update::root(rest)?,
        "__update-recover" if rest.is_empty() => update::recover_root()?,
        "__update-finalize" if rest.len() == 1 => update::finalize_root(&rest[0])?,
        "__update-plugin" if rest.is_empty() => {
            print!("{}", include_str!("../menu/vpn-split.1m.sh"))
        }
        "ui" => ui::run(&p, rest)?,
        "__ui-worker" => ui::worker(&p, rest)?,
        "__ui-network" if rest.is_empty() => ui::network::worker(&p).map_err(|e| e.to_string())?,
        "routing-plan" => diag::routing_plan(&sys::RealSys, &p)?,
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
