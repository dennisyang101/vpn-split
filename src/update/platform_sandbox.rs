//! Test-only system operations. Never compiled into the shipped CLI.
use super::*;
use std::{
    cell::{Cell, RefCell},
    rc::Rc,
};
thread_local! { static SYSTEM: RefCell<Option<Rc<System>>> = const { RefCell::new(None) }; }
pub struct System {
    pub helper: PathBuf,
    pub pending: PathBuf,
    pub pid: PathBuf,
    pub state: Cell<Service>,
    pub failures: RefCell<Vec<String>>,
    pub events: RefCell<Vec<String>>,
}
pub struct Scope;
impl Drop for Scope {
    fn drop(&mut self) {
        SYSTEM.with(|s| {
            s.replace(None);
        });
    }
}
pub fn enter(system: Rc<System>) -> Scope {
    SYSTEM.with(|s| {
        assert!(s.borrow().is_none());
        s.replace(Some(system));
    });
    Scope
}
pub fn with<T>(f: impl FnOnce(&System) -> T) -> Option<T> {
    SYSTEM.with(|s| s.borrow().as_ref().map(|s| f(s)))
}
impl System {
    pub fn before_write(&self, component: usize) -> Result<()> {
        let interruption = format!("interrupt{component}");
        if self.failures.borrow().first() == Some(&interruption) {
            self.failures.borrow_mut().remove(0);
            panic!("simulated interruption during component replacement");
        }
        Ok(())
    }
    pub fn detect(&self) -> Result<Service> {
        let state = self.state.get();
        if state == Service::Active {
            let pid = observed_pid(&self.pid, unsafe { libc::geteuid() }, &|_| {
                Err(std::io::Error::from_raw_os_error(libc::EPERM))
            })?;
            if !known_launch_state(Some(0), "state = running\npid = 42\n", pid) {
                return Ok(Service::Unknown);
            }
        }
        Ok(state)
    }
    pub fn launch(&self, args: &[&str]) -> Result<()> {
        let action = match args.first().copied() {
            Some("bootout") => "stop",
            Some("bootstrap") => "start",
            _ => return Err("unexpected sandbox system operation".into()),
        };
        self.events.borrow_mut().push(action.into());
        if self.failures.borrow().first().is_some_and(|s| s == action) {
            self.failures.borrow_mut().remove(0);
            return Err(format!("injected {action}").into());
        }
        self.state.set(if action == "stop" {
            Service::Stopped
        } else {
            Service::Active
        });
        Ok(())
    }
}
