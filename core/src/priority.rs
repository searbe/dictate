//! Dictate's share of the processor while it's turning a dictation into text. SteamOS's foreground_booster gives
//! the focused app's processes 100 times the normal weight (10000), and several apps keep it after they lose the
//! focus (Firefox, Discord, Steam, Konsole). Dictate is rarely focused: at the normal weight (100), with a busy app
//! focused (a virtual machine), a dictation took two and a half minutes to come out. So for the seconds it's
//! working on one, it asks systemd for the focused app's weight for its own unit (llama-server, its child, is in it
//! too), and goes back to normal after: it doesn't stand up to a game the rest of the time.
use std::sync::atomic::{AtomicBool, Ordering};

use zbus::zvariant::Value;

pub const WORKING: u64 = 10000;
pub const NORMAL: u64 = 100;

/// The systemd unit a process is in, from its /proc/<pid>/cgroup ("0::/user.slice/.../app-dictate@x.service").
pub fn unit_of(cgroup: &str) -> Option<String> {
    let path = cgroup.lines().find_map(|line| line.strip_prefix("0::"))?;
    let unit = path.rsplit('/').find(|part| part.ends_with(".service") || part.ends_with(".scope"))?;
    Some(unit.to_string())
}

/// Our own unit, if it's Dictate's own (started from the menu or at login): not, say, the terminal it was started
/// from, whose weight isn't ours to change.
fn own_unit() -> Result<String, String> {
    let cgroup = std::fs::read_to_string("/proc/self/cgroup").map_err(|err| err.to_string())?;
    let unit = unit_of(&cgroup).ok_or("not in a systemd unit")?;
    if !unit.starts_with("app-dictate") {
        return Err(format!("started from {unit}, not as Dictate's own"));
    }
    Ok(unit)
}

/// Working (WORKING) or not (NORMAL). On a thread of its own (D-Bus); says in the log the first time it can't.
pub fn set(working: bool) {
    static SAID: AtomicBool = AtomicBool::new(false);
    std::thread::spawn(move || {
        let asked = (|| -> Result<(), String> {
            let unit = own_unit()?;
            let bus = zbus::blocking::Connection::session().map_err(|err| err.to_string())?;
            let weight = vec![("CPUWeight", Value::U64(if working { WORKING } else { NORMAL }))];
            bus.call_method(
                Some("org.freedesktop.systemd1"),
                "/org/freedesktop/systemd1",
                Some("org.freedesktop.systemd1.Manager"),
                "SetUnitProperties",
                &(unit.as_str(), true, weight),
            )
            .map_err(|err| err.to_string())?;
            Ok(())
        })();
        if let Err(why) = asked {
            if !SAID.swap(true, Ordering::Relaxed) {
                crate::log!("priority: can't raise Dictate's share of the processor while it works: {why}");
            }
        }
    });
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_unit_is_the_last_service_or_scope_in_the_cgroup_path() {
        let from_the_menu = "0::/user.slice/user-1000.slice/user@1000.service/app.slice/app-dictate@2e23ae6a.service\n";
        assert_eq!(unit_of(from_the_menu).as_deref(), Some("app-dictate@2e23ae6a.service"));
        let from_a_terminal = "0::/user.slice/user-1000.slice/user@1000.service/app.slice/app-org.kde.konsole-3087444.scope\n";
        assert_eq!(unit_of(from_a_terminal).as_deref(), Some("app-org.kde.konsole-3087444.scope"));
        assert_eq!(unit_of("0::/\n"), None);
    }
}
