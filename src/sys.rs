//! Every external command goes through `Sys` so route transactions can run against a fake table.

use std::io;
use std::process::{Command, Stdio};
use std::time::Instant;
mod deadline;
pub use deadline::DeadlineSys;

#[derive(Debug, Clone, Default)]
pub struct Out {
    pub ok: bool,
    pub stdout: String,
}

pub trait Sys: Send + Sync {
    fn run(&self, prog: &str, args: &[&str]) -> io::Result<Out>;

    fn status(&self, prog: &str, args: &[&str]) -> io::Result<Option<i32>> {
        self.run(prog, args)
            .map(|out| Some(if out.ok { 0 } else { 1 }))
    }

    fn run_env(&self, prog: &str, args: &[&str], _remove_env: &[&str]) -> io::Result<Out> {
        self.run(prog, args)
    }

    /// Absolute deadline shared by every subprocess in a diagnostic operation.
    fn run_until(
        &self,
        prog: &str,
        args: &[&str],
        remove_env: &[&str],
        until: Instant,
    ) -> io::Result<Out> {
        deadline::check(until)?;
        let out = self.run_env(prog, args, remove_env)?;
        deadline::check(until)?;
        Ok(out)
    }

    /// Exit code with stdout/stderr discarded, for status queries whose output the user shouldn't see.
    fn quiet_status(&self, prog: &str, args: &[&str]) -> io::Result<Option<i32>> {
        self.status(prog, args)
    }

    /// stdout of a successful run; None on spawn failure or non-zero exit.
    fn output(&self, prog: &str, args: &[&str]) -> Option<String> {
        self.run(prog, args).ok().filter(|o| o.ok).map(|o| o.stdout)
    }

    fn succeeds(&self, prog: &str, args: &[&str]) -> bool {
        self.run(prog, args).is_ok_and(|o| o.ok)
    }
}

/// Resolves programs via PATH; `main` pins PATH to system dirs when running as root.
pub struct RealSys;

impl Sys for RealSys {
    fn run_until(
        &self,
        prog: &str,
        args: &[&str],
        remove_env: &[&str],
        until: Instant,
    ) -> io::Result<Out> {
        deadline::run(prog, args, remove_env, until)
    }

    fn quiet_status(&self, prog: &str, args: &[&str]) -> io::Result<Option<i32>> {
        let status = Command::new(prog)
            .args(args)
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .status()?;
        Ok(status.code())
    }

    fn status(&self, prog: &str, args: &[&str]) -> io::Result<Option<i32>> {
        Command::new(prog).args(args).status().map(|s| s.code())
    }

    fn run_env(&self, prog: &str, args: &[&str], remove_env: &[&str]) -> io::Result<Out> {
        let mut command = Command::new(prog);
        command
            .args(args)
            .stdin(Stdio::null())
            .stderr(Stdio::null());
        for key in remove_env {
            command.env_remove(key);
        }
        let out = command.output()?;
        Ok(Out {
            ok: out.status.success(),
            stdout: String::from_utf8_lossy(&out.stdout).into_owned(),
        })
    }
    fn run(&self, prog: &str, args: &[&str]) -> io::Result<Out> {
        let out = Command::new(prog)
            .args(args)
            .stdin(Stdio::null())
            .stderr(Stdio::null())
            .output()?;
        Ok(Out {
            ok: out.status.success(),
            stdout: String::from_utf8_lossy(&out.stdout).into_owned(),
        })
    }
}

#[cfg(test)]
pub mod fake {
    use super::{Out, Sys};
    use crate::routes::{parse_table, Route};
    use std::collections::{HashMap, HashSet};
    use std::io;
    use std::net::Ipv4Addr;
    use std::sync::Mutex;

    pub type Hook = Box<dyn FnOnce() + Send>;

    /// In-memory routing table that `route add/delete` mutate, with per-target failure injection.
    #[derive(Default)]
    pub struct FakeSys {
        pub table: Mutex<Vec<Route>>,
        ifconfig: Mutex<String>,
        dns: Mutex<HashMap<String, Vec<String>>>,
        pub fail_add: Mutex<HashSet<String>>,
        pub fail_delete: Mutex<HashSet<String>>,
        /// Targets the "kernel" binds to en0 regardless of gateway (VPN flap).
        pub wrong_iface: Mutex<HashSet<String>>,
        netstat_fails: Mutex<bool>,
        /// Runs once on the netstat call after skipping `.0` calls, to inject events mid-transaction.
        pub on_netstat: Mutex<Option<(usize, Hook)>>,
        pub calls: Mutex<Vec<String>>,
    }

    impl FakeSys {
        pub fn new() -> Self {
            Self::default()
        }
        pub fn set_table(&self, netstat: &str) {
            *self.table.lock().unwrap() = parse_table(netstat);
        }
        pub fn set_ifconfig(&self, text: &str) {
            *self.ifconfig.lock().unwrap() = text.into();
        }
        pub fn set_dns(&self, name: &str, ips: &[&str]) {
            self.dns
                .lock()
                .unwrap()
                .insert(name.into(), ips.iter().map(|s| s.to_string()).collect());
        }
        pub fn fail_netstat(&self, on: bool) {
            *self.netstat_fails.lock().unwrap() = on;
        }
        pub fn has_route(&self, dest: &str) -> bool {
            self.table.lock().unwrap().iter().any(|r| r.dest == dest)
        }
        pub fn mutations(&self) -> Vec<String> {
            self.calls
                .lock()
                .unwrap()
                .iter()
                .filter(|c| c.starts_with("route -n add") || c.starts_with("route -n delete"))
                .cloned()
                .collect()
        }

        fn netstat(&self) -> Out {
            let hook = {
                let mut slot = self.on_netstat.lock().unwrap();
                match slot.as_mut() {
                    Some((skip, _)) if *skip > 0 => {
                        *skip -= 1;
                        None
                    }
                    _ => slot.take(),
                }
            };
            if let Some((_, hook)) = hook {
                hook();
            }
            if *self.netstat_fails.lock().unwrap() {
                return Out::default();
            }
            let mut s =
                String::from("Routing tables\nInternet:\nDestination Gateway Flags Netif Expire\n");
            for r in self.table.lock().unwrap().iter() {
                s.push_str(&format!("{} {} UGSc {}\n", r.dest, r.hop.gw, r.hop.iface));
            }
            Out {
                ok: true,
                stdout: s,
            }
        }

        fn iface_for_gw(&self, gw: &str) -> String {
            let text = self.ifconfig.lock().unwrap().clone();
            let mut current = "";
            for line in text.lines() {
                if !line.starts_with(char::is_whitespace) {
                    current = line.split(':').next().unwrap_or("");
                }
                if line.contains(&format!("--> {gw} ")) {
                    return current.to_string();
                }
            }
            "en0".into()
        }

        fn add(&self, dest: &str, gw: &str) -> Out {
            if self.fail_add.lock().unwrap().contains(dest) {
                return Out::default();
            }
            let iface = if self.wrong_iface.lock().unwrap().contains(dest) {
                "en0".into()
            } else {
                self.iface_for_gw(gw)
            };
            let mut table = self.table.lock().unwrap();
            if table.iter().any(|r| r.dest == dest) {
                return Out::default();
            }
            table.push(Route {
                dest: dest.into(),
                hop: crate::routes::Hop {
                    gw: gw.into(),
                    iface,
                },
            });
            Out {
                ok: true,
                stdout: String::new(),
            }
        }

        fn delete(&self, dest: &str, gw: &str) -> Out {
            if self.fail_delete.lock().unwrap().contains(dest) {
                return Out::default();
            }
            let mut table = self.table.lock().unwrap();
            let before = table.len();
            table.retain(|r| !(r.dest == dest && r.hop.gw == gw));
            Out {
                ok: table.len() < before,
                stdout: String::new(),
            }
        }

        fn get(&self, ip: &str) -> Out {
            let Ok(ip) = ip.parse::<Ipv4Addr>() else {
                return Out::default();
            };
            let table = self.table.lock().unwrap();
            let best = table
                .iter()
                .filter_map(|r| {
                    let (net, len) = r.dest.split_once('/')?;
                    let (net, len): (Ipv4Addr, u32) = (net.parse().ok()?, len.parse().ok()?);
                    let mask = if len == 0 { 0 } else { u32::MAX << (32 - len) };
                    (u32::from(ip) & mask == u32::from(net) & mask).then_some((len, r))
                })
                .max_by_key(|(len, _)| *len);
            match best {
                Some((_, r)) => Out {
                    ok: true,
                    stdout: format!("   route to: {ip}\n  interface: {}\n", r.hop.iface),
                },
                None => Out::default(),
            }
        }

        fn ifconfig_for(&self, iface: Option<&str>) -> Out {
            let text = self.ifconfig.lock().unwrap().clone();
            let Some(iface) = iface else {
                return Out {
                    ok: true,
                    stdout: text,
                };
            };
            let mut block = String::new();
            let mut inside = false;
            for line in text.lines() {
                if !line.starts_with(char::is_whitespace) {
                    inside = line.starts_with(&format!("{iface}:"));
                }
                if inside {
                    block.push_str(line);
                    block.push('\n');
                }
            }
            Out {
                ok: !block.is_empty(),
                stdout: block,
            }
        }

        fn dscacheutil(&self, name: &str) -> Out {
            let ips = self
                .dns
                .lock()
                .unwrap()
                .get(name)
                .cloned()
                .unwrap_or_default();
            Out {
                ok: true,
                stdout: ips
                    .iter()
                    .map(|ip| format!("name: {name}\nip_address: {ip}\n\n"))
                    .collect(),
            }
        }
    }

    impl Sys for FakeSys {
        fn run(&self, prog: &str, args: &[&str]) -> io::Result<Out> {
            self.calls
                .lock()
                .unwrap()
                .push(format!("{prog} {}", args.join(" ")));
            Ok(match (prog, args) {
                ("netstat", _) => self.netstat(),
                ("route", ["-n", "add", "-net", dest, gw]) => self.add(dest, gw),
                ("route", ["-n", "delete", "-net", dest, gw]) => self.delete(dest, gw),
                ("route", ["-n", "get", ip]) | ("route", ["-n", "get", "-ifscope", _, ip]) => {
                    self.get(ip)
                }
                ("ifconfig", []) => self.ifconfig_for(None),
                ("ifconfig", [iface]) => self.ifconfig_for(Some(iface)),
                ("dscacheutil", ["-q", "host", "-a", "name", name]) => self.dscacheutil(name),
                _ => Out::default(),
            })
        }
    }
}
