//! Firmware upload through the PX4/ArduPilot serial bootloader.
//!
//! The bootloader occupies the first flash sectors, enumerates as a USB
//! CDC-ACM port for a few seconds after power-up, and programs the
//! application region behind it over a byte protocol: a command is an
//! opcode, its operands, and `EOC`; a reply is any payload followed by
//! `INSYNC` and a status byte. The application region starts at the
//! bootloader's load address, so an ELF is flattened to a binary image
//! whose first byte is that address and streamed from offset 0.
//!
//! Only the bootloader answers the protocol: an application without a
//! USB stack stays silent until the board is power-cycled, so the
//! uploader polls for sync until the bootloader window opens.

use anyhow::{Context, Result, bail};
use clap::Args as ClapArgs;
use std::fs::{File, OpenOptions};
use std::io::{Read, Write};
use std::os::unix::fs::OpenOptionsExt;
use std::os::unix::io::AsRawFd;
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};

const OK: u8 = 0x10;
const FAILED: u8 = 0x11;
const INSYNC: u8 = 0x12;
const INVALID: u8 = 0x13;
const BAD_SILICON_REV: u8 = 0x14;
const EOC: u8 = 0x20;
const GET_SYNC: u8 = 0x21;
const GET_DEVICE: u8 = 0x22;
const CHIP_ERASE: u8 = 0x23;
const PROG_MULTI: u8 = 0x27;
const GET_CRC: u8 = 0x29;
const GET_CHIP: u8 = 0x2c;
const GET_CHIP_DES: u8 = 0x2e;
const REBOOT: u8 = 0x30;

const INFO_BL_REV: u8 = 1;
const INFO_BOARD_ID: u8 = 2;
const INFO_BOARD_REV: u8 = 3;
const INFO_FLASH_SIZE: u8 = 4;

/// Protocol revisions the command set here is valid for.
const BL_REV_MIN: u32 = 2;
const BL_REV_MAX: u32 = 5;

/// Largest `PROG_MULTI` payload the bootloader's receive buffer holds.
const PROG_MULTI_MAX: usize = 252;

const REPLY_TIMEOUT: Duration = Duration::from_secs(2);
/// A full-chip erase of a 2 MB part takes several seconds.
const ERASE_TIMEOUT: Duration = Duration::from_secs(30);
const CRC_TIMEOUT: Duration = Duration::from_secs(10);

#[derive(ClapArgs, Debug)]
pub struct Args {
    /// Serial port of the bootloader (e.g. /dev/ttyACM0).
    #[arg(long, conflicts_with = "usb")]
    port: Option<PathBuf>,
    /// Select the port by USB id, `VID:PID` or `VID:PID:SERIAL` (hex ids).
    #[arg(long)]
    usb: Option<String>,
    /// Board type the bootloader must report; refused on mismatch.
    #[arg(long)]
    board_id: Option<u32>,
    /// Flash address the image is linked at: the bootloader's
    /// application load address.
    #[arg(long, value_parser = parse_u32)]
    base: Option<u32>,
    /// Seconds to wait for the bootloader to answer.
    #[arg(long, default_value_t = 60)]
    wait: u64,
    /// Print the bootloader's identification and exit.
    #[arg(long)]
    identify: bool,
    /// ELF to upload (required unless --identify).
    elf: Option<PathBuf>,
}

fn parse_u32(s: &str) -> Result<u32, String> {
    let parsed = match s.strip_prefix("0x").or_else(|| s.strip_prefix("0X")) {
        Some(hex) => u32::from_str_radix(hex, 16),
        None => s.parse(),
    };
    parsed.map_err(|e| format!("{s:?}: {e}"))
}

pub fn run(args: Args) -> Result<()> {
    let image = match (&args.elf, args.identify) {
        (Some(elf), _) => {
            let base = args
                .base
                .context("--base is required to check the ELF's load address")?;
            let bytes = std::fs::read(elf).with_context(|| format!("reading {}", elf.display()))?;
            Some(flatten_elf(&bytes, base).with_context(|| format!("{}", elf.display()))?)
        }
        (None, true) => None,
        (None, false) => bail!("an ELF path is required unless --identify is given"),
    };

    let mut bl = wait_for_bootloader(&args)?;
    let id = bl.identify()?;
    eprintln!(
        "==> bootloader rev {} board id {} rev {} flash {} KB{}",
        id.bl_rev,
        id.board_id,
        id.board_rev,
        id.flash_size / 1024,
        id.chip_description
            .as_deref()
            .map(|d| format!(" chip {d}"))
            .unwrap_or_default()
    );
    if let Some(expected) = args.board_id
        && expected != id.board_id
    {
        bail!(
            "bootloader reports board id {}, manifest expects {}",
            id.board_id,
            expected
        );
    }

    let Some(image) = image else {
        return Ok(());
    };
    if image.len() > id.flash_size as usize {
        bail!(
            "image is {} bytes, application region holds {}",
            image.len(),
            id.flash_size
        );
    }

    eprintln!("==> erase");
    bl.chip_erase()?;
    eprintln!("==> program {} bytes", image.len());
    bl.program(&image)?;
    eprintln!("==> verify");
    let reported = bl.get_crc()?;
    let expected = image_crc(&image, id.flash_size as usize);
    if reported != expected {
        bail!("flash CRC {reported:#010x} differs from image CRC {expected:#010x}");
    }
    eprintln!("==> reboot");
    bl.reboot(id.bl_rev)?;
    Ok(())
}

/// Polls the port until the bootloader answers a sync request, re-resolving
/// a `--usb` selection on each attempt since a power cycle re-enumerates
/// the device.
fn wait_for_bootloader(args: &Args) -> Result<Bootloader> {
    let deadline = Instant::now() + Duration::from_secs(args.wait);
    let mut hinted = false;
    loop {
        let path = match (&args.port, &args.usb) {
            (Some(port), _) => Some(port.clone()),
            (None, Some(usb)) => find_usb_port(usb)?,
            (None, None) => bail!("one of --port or --usb is required"),
        };
        if let Some(path) = path {
            match Port::open(&path) {
                Ok(port) => {
                    let mut bl = Bootloader { port };
                    if bl.sync().is_ok() {
                        eprintln!("==> bootloader on {}", path.display());
                        return Ok(bl);
                    }
                }
                // The node exists but is closed to this user; retrying
                // would only run out the bootloader window.
                Err(e)
                    if e.downcast_ref::<std::io::Error>()
                        .is_some_and(|io| io.kind() == std::io::ErrorKind::PermissionDenied) =>
                {
                    return Err(e).with_context(|| {
                        format!(
                            "{} is not writable by this user; add a udev rule or join its group",
                            path.display()
                        )
                    });
                }
                Err(_) => {}
            }
        }
        if Instant::now() >= deadline {
            bail!(
                "no bootloader answered within {} s; power-cycle the board so its bootloader window opens",
                args.wait
            );
        }
        if !hinted {
            eprintln!(
                "==> waiting for the bootloader; power-cycle the board if an application is running"
            );
            hinted = true;
        }
        std::thread::sleep(Duration::from_millis(500));
    }
}

/// Resolves `VID:PID[:SERIAL]` to a tty device through sysfs: each USB
/// serial port's `device` link points at its interface, whose parent
/// directory carries the device's `idVendor`, `idProduct` and `serial`.
fn find_usb_port(spec: &str) -> Result<Option<PathBuf>> {
    let mut parts = spec.split(':');
    let (Some(vid), Some(pid)) = (parts.next(), parts.next()) else {
        bail!("--usb expects VID:PID or VID:PID:SERIAL, got {spec:?}");
    };
    let serial = parts.next();
    let matches = |dir: &Path, attr: &str, want: &str| {
        std::fs::read_to_string(dir.join(attr))
            .map(|s| s.trim().eq_ignore_ascii_case(want))
            .unwrap_or(false)
    };
    let Ok(entries) = std::fs::read_dir("/sys/class/tty") else {
        return Ok(None);
    };
    let mut names: Vec<_> = entries
        .filter_map(|e| e.ok())
        .map(|e| e.file_name())
        .collect();
    names.sort();
    for name in names {
        let usb_device = Path::new("/sys/class/tty")
            .join(&name)
            .join("device")
            .join("..");
        if matches(&usb_device, "idVendor", vid)
            && matches(&usb_device, "idProduct", pid)
            && serial.is_none_or(|s| matches(&usb_device, "serial", s))
        {
            return Ok(Some(Path::new("/dev").join(name)));
        }
    }
    Ok(None)
}

/// Flattens the ELF's `PT_LOAD` segments into one image whose byte 0 is
/// flash address `base`; gaps between segments read as erased flash
/// (`0xff`). Segments are placed by physical address, so `.data` lands
/// at its flash copy.
fn flatten_elf(elf: &[u8], base: u32) -> Result<Vec<u8>> {
    const PT_LOAD: u32 = 1;
    const EM_ARM: u16 = 40;
    let u16_at = |off: usize| -> Result<u16> {
        let b = elf.get(off..off + 2).context("truncated ELF header")?;
        Ok(u16::from_le_bytes([b[0], b[1]]))
    };
    let u32_at = |off: usize| -> Result<u32> {
        let b = elf.get(off..off + 4).context("truncated ELF header")?;
        Ok(u32::from_le_bytes([b[0], b[1], b[2], b[3]]))
    };
    if elf.get(0..4) != Some(b"\x7fELF") {
        bail!("not an ELF file");
    }
    if elf[4] != 1 || elf[5] != 1 {
        bail!("not a little-endian ELF32 file");
    }
    if u16_at(18)? != EM_ARM {
        bail!("not an ARM ELF file");
    }
    let phoff = u32_at(28)? as usize;
    let phentsize = u16_at(42)? as usize;
    let phnum = u16_at(44)? as usize;

    let mut segments: Vec<(u32, &[u8])> = Vec::new();
    for i in 0..phnum {
        let ph = phoff + i * phentsize;
        if u32_at(ph)? != PT_LOAD {
            continue;
        }
        let offset = u32_at(ph + 4)? as usize;
        let paddr = u32_at(ph + 12)?;
        let filesz = u32_at(ph + 16)? as usize;
        if filesz == 0 {
            continue;
        }
        let data = elf
            .get(offset..offset + filesz)
            .with_context(|| format!("segment {i} exceeds the file"))?;
        segments.push((paddr, data));
    }
    segments.sort_by_key(|(paddr, _)| *paddr);
    let Some(&(lowest, _)) = segments.first() else {
        bail!("no loadable segments");
    };
    if lowest != base {
        bail!("image starts at {lowest:#010x}, the bootloader loads applications at {base:#010x}");
    }
    let end = segments
        .iter()
        .map(|(paddr, data)| *paddr as usize + data.len())
        .max()
        .unwrap();
    let mut image = vec![0xff; end - base as usize];
    for (paddr, data) in segments {
        let start = (paddr - base) as usize;
        image[start..start + data.len()].copy_from_slice(data);
    }
    // The bootloader programs in words.
    image.resize(image.len().next_multiple_of(4), 0xff);
    Ok(image)
}

/// CRC-32 (reflected polynomial `0xEDB88320`, zero initial state, no
/// final inversion) of the image padded with erased flash to
/// `region_len`: the bootloader's `GET_CRC` covers the whole
/// application region.
fn image_crc(image: &[u8], region_len: usize) -> u32 {
    let mut table = [0u32; 256];
    for (i, entry) in table.iter_mut().enumerate() {
        let mut c = i as u32;
        for _ in 0..8 {
            c = if c & 1 != 0 {
                0xEDB8_8320 ^ (c >> 1)
            } else {
                c >> 1
            };
        }
        *entry = c;
    }
    let mut state = 0u32;
    let mut feed = |byte: u8| {
        state = table[((state ^ byte as u32) & 0xff) as usize] ^ (state >> 8);
    };
    for &b in image {
        feed(b);
    }
    for _ in image.len()..region_len {
        feed(0xff);
    }
    state
}

struct Identity {
    bl_rev: u32,
    board_id: u32,
    board_rev: u32,
    flash_size: u32,
    chip_description: Option<String>,
}

struct Bootloader {
    port: Port,
}

impl Bootloader {
    /// Discards pending input and requests a sync; `Err` when nothing
    /// speaking the protocol is on the port.
    fn sync(&mut self) -> Result<()> {
        self.port.flush_input();
        self.port.write_all(&[GET_SYNC, EOC])?;
        self.get_sync(REPLY_TIMEOUT)
    }

    fn get_sync(&mut self, timeout: Duration) -> Result<()> {
        let mut reply = [0u8; 2];
        self.port.read_exact(&mut reply, timeout)?;
        if reply[0] != INSYNC {
            bail!(
                "bootloader out of sync: {:#04x} instead of INSYNC",
                reply[0]
            );
        }
        match reply[1] {
            OK => Ok(()),
            FAILED => bail!("bootloader reports the operation failed"),
            INVALID => bail!("bootloader reports an invalid operation"),
            BAD_SILICON_REV => bail!("bootloader reports an unsupported silicon revision"),
            other => bail!("bootloader replied {other:#04x} instead of OK"),
        }
    }

    fn read_u32(&mut self, timeout: Duration) -> Result<u32> {
        let mut bytes = [0u8; 4];
        self.port.read_exact(&mut bytes, timeout)?;
        Ok(u32::from_le_bytes(bytes))
    }

    fn get_info(&mut self, param: u8) -> Result<u32> {
        self.port.write_all(&[GET_DEVICE, param, EOC])?;
        let value = self.read_u32(REPLY_TIMEOUT)?;
        self.get_sync(REPLY_TIMEOUT)?;
        Ok(value)
    }

    fn identify(&mut self) -> Result<Identity> {
        let bl_rev = self.get_info(INFO_BL_REV)?;
        if !(BL_REV_MIN..=BL_REV_MAX).contains(&bl_rev) {
            bail!("bootloader protocol revision {bl_rev} is outside {BL_REV_MIN}..={BL_REV_MAX}");
        }
        let board_id = self.get_info(INFO_BOARD_ID)?;
        let board_rev = self.get_info(INFO_BOARD_REV)?;
        let flash_size = self.get_info(INFO_FLASH_SIZE)?;
        let chip_description = if bl_rev >= 5 {
            // Chip id and description arrived with protocol revision 5.
            self.port.write_all(&[GET_CHIP, EOC])?;
            let _chip_id = self.read_u32(REPLY_TIMEOUT)?;
            self.get_sync(REPLY_TIMEOUT)?;
            self.port.write_all(&[GET_CHIP_DES, EOC])?;
            let len = self.read_u32(REPLY_TIMEOUT)? as usize;
            let mut text = vec![0u8; len];
            self.port.read_exact(&mut text, REPLY_TIMEOUT)?;
            self.get_sync(REPLY_TIMEOUT)?;
            Some(String::from_utf8_lossy(&text).into_owned())
        } else {
            None
        };
        Ok(Identity {
            bl_rev,
            board_id,
            board_rev,
            flash_size,
            chip_description,
        })
    }

    fn chip_erase(&mut self) -> Result<()> {
        self.port.write_all(&[CHIP_ERASE, EOC])?;
        self.get_sync(ERASE_TIMEOUT)
    }

    fn program(&mut self, image: &[u8]) -> Result<()> {
        let mut packet = Vec::with_capacity(PROG_MULTI_MAX + 3);
        for (i, chunk) in image.chunks(PROG_MULTI_MAX).enumerate() {
            packet.clear();
            packet.push(PROG_MULTI);
            packet.push(chunk.len() as u8);
            packet.extend_from_slice(chunk);
            packet.push(EOC);
            self.port.write_all(&packet)?;
            self.get_sync(REPLY_TIMEOUT)
                .with_context(|| format!("programming chunk {i} at {:#x}", i * PROG_MULTI_MAX))?;
        }
        Ok(())
    }

    fn get_crc(&mut self) -> Result<u32> {
        self.port.write_all(&[GET_CRC, EOC])?;
        let crc = self.read_u32(CRC_TIMEOUT)?;
        self.get_sync(REPLY_TIMEOUT)?;
        Ok(crc)
    }

    fn reboot(&mut self, bl_rev: u32) -> Result<()> {
        self.port.write_all(&[REBOOT, EOC])?;
        // Revision 3 and later acknowledge before resetting.
        if bl_rev >= 3 {
            self.get_sync(REPLY_TIMEOUT)?;
        }
        Ok(())
    }
}

/// A tty in raw mode whose reads return within 100 ms.
struct Port {
    file: File,
}

impl Port {
    fn open(path: &Path) -> Result<Self> {
        // O_NONBLOCK keeps the open from waiting on a modem line; the
        // flag is cleared once the line discipline is configured.
        let file = OpenOptions::new()
            .read(true)
            .write(true)
            .custom_flags(libc::O_NOCTTY | libc::O_NONBLOCK)
            .open(path)
            .with_context(|| format!("opening {}", path.display()))?;
        let fd = file.as_raw_fd();
        // SAFETY: `fd` is open for the lifetime of `file`; termios and
        // fcntl are called with initialized arguments of the documented
        // types, and every return code is checked.
        unsafe {
            let mut tio: libc::termios = std::mem::zeroed();
            if libc::tcgetattr(fd, &mut tio) != 0 {
                return Err(std::io::Error::last_os_error())
                    .with_context(|| format!("tcgetattr on {}", path.display()));
            }
            libc::cfmakeraw(&mut tio);
            tio.c_cflag |= libc::CLOCAL | libc::CREAD;
            tio.c_cflag &= !libc::CRTSCTS;
            libc::cfsetispeed(&mut tio, libc::B115200);
            libc::cfsetospeed(&mut tio, libc::B115200);
            tio.c_cc[libc::VMIN] = 0;
            tio.c_cc[libc::VTIME] = 1;
            if libc::tcsetattr(fd, libc::TCSANOW, &tio) != 0 {
                return Err(std::io::Error::last_os_error())
                    .with_context(|| format!("tcsetattr on {}", path.display()));
            }
            let flags = libc::fcntl(fd, libc::F_GETFL);
            if flags < 0 || libc::fcntl(fd, libc::F_SETFL, flags & !libc::O_NONBLOCK) < 0 {
                return Err(std::io::Error::last_os_error())
                    .with_context(|| format!("fcntl on {}", path.display()));
            }
            libc::tcflush(fd, libc::TCIOFLUSH);
        }
        Ok(Port { file })
    }

    fn flush_input(&mut self) {
        // SAFETY: the descriptor is open; tcflush takes no pointers.
        unsafe {
            libc::tcflush(self.file.as_raw_fd(), libc::TCIFLUSH);
        }
    }

    fn write_all(&mut self, bytes: &[u8]) -> Result<()> {
        self.file
            .write_all(bytes)
            .context("writing to the bootloader port")?;
        self.file.flush().context("flushing the bootloader port")?;
        Ok(())
    }

    /// Fills `buf` or fails once `timeout` passes without it filling.
    fn read_exact(&mut self, buf: &mut [u8], timeout: Duration) -> Result<()> {
        let deadline = Instant::now() + timeout;
        let mut filled = 0;
        while filled < buf.len() {
            let n = self
                .file
                .read(&mut buf[filled..])
                .context("reading from the bootloader port")?;
            filled += n;
            if n == 0 && Instant::now() >= deadline {
                bail!(
                    "bootloader did not answer within {:?} ({filled} of {} bytes)",
                    timeout,
                    buf.len()
                );
            }
        }
        Ok(())
    }
}
