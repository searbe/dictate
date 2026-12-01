//! Wireless headsets whose USB dongle stays plugged in while the headset is off: the dongle's microphone is still
//! listed (by ALSA, so by PipeWire), and records silence. For those we know how to ask, the dongle says whether
//! the headset is on, and a microphone whose headset is off doesn't count as connected
//! (microphone::microphones): the next one in the order is recorded instead.
//!
//! Only "off" is skipped, and only when the dongle says so plainly; if it can't be asked (no permission, no
//! answer in time) the microphone counts as connected, as before. A muted headset is still on, and still
//! recorded (silence): it's never swapped for another microphone that would hear you.
//!
//! Known (through /dev/hidraw: logind lets the seat's user read it):
//! - Corsair HS70 Pro Wireless (1b1c:0a4f). Asked with the report C9 64, the dongle answers 64 b1 battery b3
//!   state: state 0 while the headset's off (the battery 0 then); on, 1, or 2 with its battery low, 4 or 5 while
//!   it's charging (HeadsetControl's lib/devices/corsair_device.hpp). Tried 2026-10-26: turning it on and off,
//!   and muting and unmuting (mute doesn't change the answer at all; b1 is 0x80 for the 2 s it takes to power
//!   down). Until 2026-11-10 only 1 counted as on, so a headset with a low battery, or charging, was taken for
//!   off: the webcam was recorded while you spoke into the headset.
use std::fs::File;
use std::io::{self, Read, Write};
use std::os::fd::AsRawFd;
use std::os::unix::fs::OpenOptionsExt;
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};

pub const ANSWER_WITHIN: f64 = 0.3; // seconds (it answers in about 3 ms)

/// How to ask a dongle whether its headset's on: Some(whether it is), or None if it didn't answer.
type Ask = fn(&mut File) -> io::Result<Option<bool>>;

/// (USB vendor, product): how to ask its dongle whether the headset's on.
const ASK: [((u16, u16), Ask); 1] = [((0x1b1c, 0x0a4f), corsair_on)];

/// The Corsair dongle's answer: whether the headset's on, or None if it didn't answer.
fn corsair_on(dongle: &mut File) -> io::Result<Option<bool>> {
    dongle.write_all(&[0xC9, 0x64])?;
    let deadline = Instant::now() + Duration::from_secs_f64(ANSWER_WITHIN);
    loop {
        let left = deadline.saturating_duration_since(Instant::now());
        if left.is_zero() {
            return Ok(None);
        }
        let mut waiting = libc::pollfd { fd: dongle.as_raw_fd(), events: libc::POLLIN, revents: 0 };
        if unsafe { libc::poll(&mut waiting, 1, left.as_millis().max(1) as libc::c_int) } <= 0 {
            return Ok(None);
        }
        let mut reply = [0u8; 64];
        let got = match dongle.read(&mut reply) {
            Ok(got) => got,
            Err(err) if matches!(err.kind(), io::ErrorKind::WouldBlock | io::ErrorKind::Interrupted) => continue,
            Err(err) => return Err(err),
        };
        if got >= 5 && reply[0] == 0x64 {
            return Ok(Some(reply[4] != 0)); // (other reports may come too: not ours)
        }
        if got == 0 {
            return Ok(None); // (the dongle's gone)
        }
    }
}

/// Where the machine's devices are listed and opened: /sys and /dev (the tests' stand-ins are elsewhere).
pub struct Headsets {
    pub sys: PathBuf,
    pub dev: PathBuf,
    /// Opens a dongle's /dev/hidrawN for asking: to read and write, without waiting.
    pub open: Box<dyn Fn(&Path) -> io::Result<File> + Send + Sync>,
}

impl Default for Headsets {
    fn default() -> Self {
        let open = |path: &Path| File::options().read(true).write(true).custom_flags(libc::O_NONBLOCK).open(path);
        Self { sys: "/sys".into(), dev: "/dev".into(), open: Box::new(open) }
    }
}

impl Headsets {
    /// The sysfs folder of the USB device ALSA's sound card number card is on, or None.
    pub fn usb_device(&self, card: u32) -> Option<PathBuf> {
        let interface = self.sys.join("class/sound").join(format!("card{card}")).join("device").canonicalize().ok()?;
        let device = interface.parent()?;
        device.join("idVendor").exists().then(|| device.to_path_buf())
    }

    /// (/dev/hidrawN, vendor, product) of the HID interface of the USB device folder device, or None.
    pub fn hidraw(&self, device: &Path) -> Option<(PathBuf, u16, u16)> {
        let mut nodes: Vec<PathBuf> = std::fs::read_dir(self.sys.join("class/hidraw"))
            .ok()?
            .filter_map(|entry| Some(entry.ok()?.path()))
            .filter(|node| node.file_name().is_some_and(|name| name.to_string_lossy().starts_with("hidraw")))
            .collect();
        nodes.sort();
        let id = |file: &str| u16::from_str_radix(std::fs::read_to_string(device.join(file)).ok()?.trim(), 16).ok();
        for node in nodes {
            let Ok(path) = node.canonicalize() else { continue };
            if path.ancestors().skip(1).any(|above| above == device) {
                return Some((self.dev.join(node.file_name()?), id("idVendor")?, id("idProduct")?));
            }
        }
        None
    }

    /// Whether the headset whose dongle is ALSA sound card card is off, as far as its dongle says: true only
    /// when it says so; false if it's on, or isn't a headset we know how to ask, or can't be asked.
    pub fn off(&self, card: u32) -> bool {
        let Some((path, vendor, product)) = self.usb_device(card).and_then(|device| self.hidraw(&device)) else {
            return false;
        };
        let Some((_, ask)) = ASK.iter().find(|(ids, _)| *ids == (vendor, product)) else { return false };
        let mut dongle = match (self.open)(&path) {
            Ok(dongle) => dongle,
            Err(err) => {
                crate::log!("headset: can't ask {} whether it's on: {err}", path.display());
                return false;
            }
        };
        match ask(&mut dongle) {
            Ok(on) => on == Some(false),
            Err(err) => {
                crate::log!("headset: couldn't ask {} whether it's on: {err}", path.display());
                false
            }
        }
    }
}

/// Whether the headset whose dongle is ALSA sound card card is off (see Headsets::off), on this machine.
pub fn off(card: u32) -> bool {
    Headsets::default().off(card)
}

#[cfg(test)]
mod tests {
    //! Asked here of a stand-in dongle, through a stand-in /sys and /dev.
    use super::*;
    use std::os::fd::{FromRawFd, OwnedFd};
    use std::sync::{Arc, Mutex};

    const ON: &str = "64 00 5a b1 01"; // (the real dongle's answers)
    const OFF: &str = "64 00 00 33 00";
    const POWERING_DOWN: &str = "64 80 5b b1 01";
    const LOW: &str = "64 00 0a b1 02"; // (per HeadsetControl)
    const CHARGING: &str = "64 00 32 b1 04";
    const CHARGED: &str = "64 00 64 b1 05";

    fn bytes(hex: &str) -> Vec<u8> {
        hex.split(' ').map(|byte| u8::from_str_radix(byte, 16).unwrap()).collect()
    }

    /// A /sys with ALSA card 2 on a USB device (a Corsair dongle unless said otherwise), its HID interface
    /// hidraw0; and /dev/hidraw0: a socket whose other end answers with answers (none: not at all).
    struct Machine {
        folder: PathBuf,
        headsets: Headsets,
        answers: Arc<Mutex<Vec<&'static str>>>,
        asked: Arc<Mutex<Vec<Vec<u8>>>>,
    }

    impl Machine {
        fn new(name: &str) -> Self {
            let folder = std::env::temp_dir().join(format!("dictate-headsets-{name}-{}", std::process::id()));
            let _ = std::fs::remove_dir_all(&folder);
            let (sys, dev) = (folder.join("sys"), folder.join("dev"));
            let usb = sys.join("devices/usb3/3-2/3-2.1");
            let hid = usb.join("3-2.1:1.3/0003:1B1C:0A4F.0001/hidraw/hidraw0");
            for made in [&usb.join("3-2.1:1.0"), &hid, &sys.join("class/sound/card2"), &sys.join("class/hidraw"), &dev] {
                std::fs::create_dir_all(made).unwrap();
            }
            std::os::unix::fs::symlink(usb.join("3-2.1:1.0"), sys.join("class/sound/card2/device")).unwrap();
            std::os::unix::fs::symlink(&hid, sys.join("class/hidraw/hidraw0")).unwrap();
            let mut ends = [0; 2]; // (a report per read, as hidraw)
            assert_eq!(unsafe { libc::socketpair(libc::AF_UNIX, libc::SOCK_SEQPACKET, 0, ends.as_mut_ptr()) }, 0);
            let (ours, mut dongle) = unsafe { (OwnedFd::from_raw_fd(ends[0]), File::from_raw_fd(ends[1])) };
            let answers = Arc::new(Mutex::new(vec![ON]));
            let asked = Arc::new(Mutex::new(Vec::new()));
            let (answering, asking) = (answers.clone(), asked.clone());
            std::thread::spawn(move || {
                let mut question = [0u8; 64];
                while let Ok(got @ 1..) = dongle.read(&mut question) {
                    asking.lock().unwrap().push(question[..got].to_vec());
                    for reply in answering.lock().unwrap().iter() {
                        let _ = dongle.write(&bytes(reply));
                    }
                }
            });
            let node = dev.join("hidraw0");
            let open = move |path: &Path| {
                assert_eq!(path, node);
                let dongle = File::from(ours.try_clone()?);
                unsafe { libc::fcntl(dongle.as_raw_fd(), libc::F_SETFL, libc::O_NONBLOCK) };
                Ok(dongle)
            };
            let machine = Self { headsets: Headsets { sys, dev, open: Box::new(open) }, folder, answers, asked };
            machine.ids("1b1c", "0a4f");
            machine
        }

        fn ids(&self, vendor: &str, product: &str) {
            let usb = self.folder.join("sys/devices/usb3/3-2/3-2.1");
            std::fs::write(usb.join("idVendor"), format!("{vendor}\n")).unwrap();
            std::fs::write(usb.join("idProduct"), format!("{product}\n")).unwrap();
        }

        fn answers(&self, answers: &[&'static str]) {
            *self.answers.lock().unwrap() = answers.to_vec();
        }
    }

    impl Drop for Machine {
        fn drop(&mut self) {
            let _ = std::fs::remove_dir_all(&self.folder);
        }
    }

    #[test]
    fn a_headset_that_is_off_is_off() {
        let machine = Machine::new("off");
        machine.answers(&[OFF]);

        assert!(machine.headsets.off(2));
        assert_eq!(*machine.asked.lock().unwrap(), [bytes("c9 64")]);
    }

    #[test]
    fn a_headset_that_is_on_is_not() {
        let machine = Machine::new("on");
        machine.answers(&[ON]);
        assert!(!machine.headsets.off(2));
        machine.answers(&[POWERING_DOWN]); // (still connected, for the 2 s it takes)
        assert!(!machine.headsets.off(2));
    }

    /// It was taken for off, so the next microphone (the webcam) was recorded while you spoke into it.
    #[test]
    fn a_headset_with_a_low_battery_or_charging_is_on() {
        let machine = Machine::new("low");
        for answer in [LOW, CHARGING, CHARGED] {
            machine.answers(&[answer]);
            assert!(!machine.headsets.off(2), "{answer}");
        }
    }

    #[test]
    fn other_reports_from_the_dongle_are_not_its_answer() {
        let machine = Machine::new("others");
        machine.answers(&["01 02 03", OFF]);

        assert!(machine.headsets.off(2));
    }

    #[test]
    fn a_dongle_that_does_not_answer_counts_as_on() {
        let machine = Machine::new("silent");
        machine.answers(&[]);

        assert!(!machine.headsets.off(2)); // (never skip a microphone without being told plainly)
    }

    #[test]
    fn a_dongle_that_cannot_be_opened_counts_as_on() {
        let mut machine = Machine::new("denied");
        machine.answers(&[OFF]);
        machine.headsets.open = Box::new(|_| Err(io::Error::from(io::ErrorKind::PermissionDenied)));

        assert!(!machine.headsets.off(2));
    }

    #[test]
    fn a_device_we_do_not_know_how_to_ask_is_not_asked() {
        let machine = Machine::new("webcam");
        machine.ids("046d", "0893"); // (a webcam)

        assert!(!machine.headsets.off(2));
        assert!(machine.asked.lock().unwrap().is_empty());
    }

    #[test]
    fn a_card_that_is_not_there_is_not_off() {
        let machine = Machine::new("missing");
        assert!(!machine.headsets.off(7));
    }
}
