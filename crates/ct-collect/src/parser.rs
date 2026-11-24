//! Pure `/proc` and Tier 0 probe tick parser.

use std::fmt;

use ct_proto::{
    CoreJiffies, CpuJiffies, CpuRaw, DiskRaw, LoadAvg, MemRaw, NetIfaceRaw, RawTick,
    PROBE_SCRIPT_VERSION,
};

/// Errors returned when parsing a Tier 0 probe header or tick.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ParseError {
    /// Missing or malformed `CTPROBE <version>` header.
    InvalidHeader(String),
    /// Probe script version is not supported by this parser.
    UnsupportedVersion(u32),
    /// Tick did not contain a `@T <uptime>` start marker.
    MissingTickStart,
    /// `@T` did not contain a valid uptime value.
    InvalidUptime(String),
    /// Tick did not contain an `@E` end marker.
    MissingTickEnd,
}

impl fmt::Display for ParseError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::InvalidHeader(line) => write!(f, "invalid probe header: {line}"),
            Self::UnsupportedVersion(v) => write!(
                f,
                "unsupported probe version {v} (expected {PROBE_SCRIPT_VERSION})"
            ),
            Self::MissingTickStart => write!(f, "missing @T tick start marker"),
            Self::InvalidUptime(raw) => write!(f, "invalid uptime in @T marker: {raw}"),
            Self::MissingTickEnd => write!(f, "missing @E tick end marker"),
        }
    }
}

impl std::error::Error for ParseError {}

/// Parses and validates the `CTPROBE <version>` stream header line.
///
/// # Errors
///
/// Returns [`ParseError::InvalidHeader`] if the line does not match `CTPROBE <u32>`,
/// or [`ParseError::UnsupportedVersion`] if the version is not [`PROBE_SCRIPT_VERSION`].
pub fn parse_header(line: &str) -> Result<u32, ParseError> {
    let trimmed = line.trim();
    let rest = trimmed
        .strip_prefix("CTPROBE ")
        .ok_or_else(|| ParseError::InvalidHeader(trimmed.to_owned()))?;
    let version: u32 = rest
        .trim()
        .parse()
        .map_err(|_| ParseError::InvalidHeader(trimmed.to_owned()))?;
    if version != PROBE_SCRIPT_VERSION {
        return Err(ParseError::UnsupportedVersion(version));
    }
    Ok(version)
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Section {
    Uptime,
    Stat,
    Meminfo,
    Loadavg,
    NetDev,
    Diskstats,
    Osrelease,
    Other,
}

impl Section {
    fn from_header_path(path: &str) -> Self {
        match path.trim() {
            "/proc/uptime" => Self::Uptime,
            "/proc/stat" => Self::Stat,
            "/proc/meminfo" => Self::Meminfo,
            "/proc/loadavg" => Self::Loadavg,
            "/proc/net/dev" => Self::NetDev,
            "/proc/diskstats" => Self::Diskstats,
            "/proc/sys/kernel/osrelease" => Self::Osrelease,
            _ => Self::Other,
        }
    }
}

/// Parses a single Tier 0 probe tick (optionally preceded by `CTPROBE <version>`)
/// into a [`RawTick`].
///
/// Missing or restricted `/proc` sections are tolerated and represented as `None`
/// or empty vectors.
///
/// # Errors
///
/// Returns [`ParseError`] if an invalid/unsupported `CTPROBE` header is present,
/// or if the `@T` / `@E` framing or uptime is missing or malformed.
pub fn parse_tick(input: &str) -> Result<RawTick, ParseError> {
    let mut uptime_secs: Option<f64> = None;
    let mut saw_start = false;
    let mut saw_end = false;
    let mut section = Section::Other;

    let mut stat_lines = Vec::new();
    let mut mem_lines = Vec::new();
    let mut loadavg_line: Option<&str> = None;
    let mut net_lines = Vec::new();
    let mut disk_lines = Vec::new();
    let mut kernel: Option<String> = None;

    for raw_line in input.lines() {
        let line = raw_line.trim_end_matches('\r');

        if !saw_start {
            let trimmed = line.trim();
            if trimmed.is_empty() {
                continue;
            }
            if trimmed.starts_with("CTPROBE") {
                parse_header(trimmed)?;
                continue;
            }
            if let Some(rest) = line
                .strip_prefix("@T ")
                .or_else(|| (line == "@T").then_some(""))
            {
                saw_start = true;
                uptime_secs = parse_uptime_str(rest);
                if uptime_secs.is_none() && !rest.trim().is_empty() {
                    return Err(ParseError::InvalidUptime(rest.trim().to_owned()));
                }
                continue;
            }
            continue;
        }

        if line.trim() == "@E" {
            saw_end = true;
            break;
        }

        if let Some(path) = line
            .strip_prefix("==> ")
            .and_then(|s| s.strip_suffix(" <=="))
        {
            section = Section::from_header_path(path);
            continue;
        }

        match section {
            Section::Uptime => {
                if uptime_secs.is_none() {
                    uptime_secs = parse_uptime_str(line);
                }
            }
            Section::Stat => stat_lines.push(line),
            Section::Meminfo => mem_lines.push(line),
            Section::Loadavg => {
                if loadavg_line.is_none() && !line.trim().is_empty() {
                    loadavg_line = Some(line);
                }
            }
            Section::NetDev => net_lines.push(line),
            Section::Diskstats => disk_lines.push(line),
            Section::Osrelease => {
                if kernel.is_none() {
                    let trimmed = line.trim();
                    if !trimmed.is_empty() {
                        kernel = Some(trimmed.to_owned());
                    }
                }
            }
            Section::Other => {}
        }
    }

    if !saw_start {
        return Err(ParseError::MissingTickStart);
    }
    if !saw_end {
        return Err(ParseError::MissingTickEnd);
    }

    let uptime_secs = uptime_secs.ok_or_else(|| ParseError::InvalidUptime(String::new()))?;

    Ok(RawTick {
        uptime_secs,
        cpu: parse_stat(&stat_lines),
        mem: parse_meminfo(&mem_lines),
        loadavg: loadavg_line.and_then(parse_loadavg),
        net: parse_net_dev(&net_lines),
        disks: parse_diskstats(&disk_lines),
        kernel,
    })
}

pub(crate) fn parse_uptime_str(s: &str) -> Option<f64> {
    let token = s.split_whitespace().next()?;
    let val: f64 = token.parse().ok()?;
    if val.is_finite() && val >= 0.0 {
        Some(val)
    } else {
        None
    }
}

fn parse_cpu_jiffies<'a>(mut fields: impl Iterator<Item = &'a str>) -> Option<CpuJiffies> {
    let user = fields.next()?.parse().ok()?;
    let nice = fields.next()?.parse().ok()?;
    let system = fields.next()?.parse().ok()?;
    let idle = fields.next()?.parse().ok()?;
    let iowait = fields.next().and_then(|s| s.parse().ok()).unwrap_or(0);
    let irq = fields.next().and_then(|s| s.parse().ok()).unwrap_or(0);
    let softirq = fields.next().and_then(|s| s.parse().ok()).unwrap_or(0);
    let steal = fields.next().and_then(|s| s.parse().ok()).unwrap_or(0);

    Some(CpuJiffies {
        user,
        nice,
        system,
        idle,
        iowait,
        irq,
        softirq,
        steal,
    })
}

fn parse_stat(lines: &[&str]) -> Option<CpuRaw> {
    let mut total: Option<CpuJiffies> = None;
    let mut cores = Vec::new();

    for line in lines {
        let mut parts = line.split_whitespace();
        let Some(label) = parts.next() else {
            continue;
        };

        if label == "cpu" {
            total = parse_cpu_jiffies(parts);
        } else if let Some(id_str) = label.strip_prefix("cpu") {
            if !id_str.is_empty() && id_str.bytes().all(|b| b.is_ascii_digit()) {
                if let (Ok(id), Some(jiffies)) = (id_str.parse::<u32>(), parse_cpu_jiffies(parts)) {
                    cores.push(CoreJiffies { id, jiffies });
                }
            }
        }
    }

    total.map(|total| CpuRaw { total, cores })
}

fn parse_meminfo(lines: &[&str]) -> Option<MemRaw> {
    let mut total_bytes: Option<u64> = None;
    let mut free_bytes = 0_u64;
    let mut available_bytes: Option<u64> = None;
    let mut buffers_bytes = 0_u64;
    let mut cached_bytes = 0_u64;
    let mut swap_total_bytes = 0_u64;
    let mut swap_free_bytes = 0_u64;

    for line in lines {
        let Some((key, rest)) = line.split_once(':') else {
            continue;
        };
        let Some(val_str) = rest.split_whitespace().next() else {
            continue;
        };
        let Ok(kib) = val_str.parse::<u64>() else {
            continue;
        };
        let bytes = kib.saturating_mul(1024);

        match key.trim() {
            "MemTotal" => total_bytes = Some(bytes),
            "MemFree" => free_bytes = bytes,
            "MemAvailable" => available_bytes = Some(bytes),
            "Buffers" => buffers_bytes = bytes,
            "Cached" => cached_bytes = bytes,
            "SwapTotal" => swap_total_bytes = bytes,
            "SwapFree" => swap_free_bytes = bytes,
            _ => {}
        }
    }

    total_bytes.map(|total_bytes| MemRaw {
        total_bytes,
        free_bytes,
        available_bytes,
        buffers_bytes,
        cached_bytes,
        swap_total_bytes,
        swap_free_bytes,
    })
}

fn parse_loadavg(line: &str) -> Option<LoadAvg> {
    let mut parts = line.split_whitespace();
    let one: f64 = parts.next()?.parse().ok()?;
    let five: f64 = parts.next()?.parse().ok()?;
    let fifteen: f64 = parts.next()?.parse().ok()?;
    if one.is_finite() && five.is_finite() && fifteen.is_finite() {
        Some(LoadAvg { one, five, fifteen })
    } else {
        None
    }
}

fn next_u64<'a>(fields: &mut impl Iterator<Item = &'a str>) -> Option<u64> {
    fields.next()?.parse().ok()
}

pub(crate) fn parse_net_dev(lines: &[&str]) -> Vec<NetIfaceRaw> {
    let mut out = Vec::new();
    for line in lines {
        let Some((name_part, stats_part)) = line.split_once(':') else {
            continue;
        };
        let name = name_part.trim();
        if name.is_empty() {
            continue;
        }
        let mut fields = stats_part.split_whitespace();
        let Some(rx_bytes) = next_u64(&mut fields) else {
            continue;
        };
        let Some(rx_packets) = next_u64(&mut fields) else {
            continue;
        };
        let Some(rx_errs) = next_u64(&mut fields) else {
            continue;
        };
        let Some(rx_drop) = next_u64(&mut fields) else {
            continue;
        };
        // Skip rx fifo, frame, compressed, multicast (indices 4..=7).
        if next_u64(&mut fields).is_none()
            || next_u64(&mut fields).is_none()
            || next_u64(&mut fields).is_none()
            || next_u64(&mut fields).is_none()
        {
            continue;
        }
        let Some(tx_bytes) = next_u64(&mut fields) else {
            continue;
        };
        let Some(tx_packets) = next_u64(&mut fields) else {
            continue;
        };
        let Some(tx_errs) = next_u64(&mut fields) else {
            continue;
        };
        let Some(tx_drop) = next_u64(&mut fields) else {
            continue;
        };
        if !fields.all(|s| s.parse::<u64>().is_ok()) {
            continue;
        }
        out.push(NetIfaceRaw {
            name: name.to_owned(),
            rx_bytes,
            rx_packets,
            rx_errs,
            rx_drop,
            tx_bytes,
            tx_packets,
            tx_errs,
            tx_drop,
        });
    }
    out
}

fn parse_diskstats(lines: &[&str]) -> Vec<DiskRaw> {
    let mut out = Vec::new();
    for line in lines {
        let mut fields = line.split_whitespace();
        let Some(name) = fields.nth(2) else {
            continue;
        };
        let Some(reads_completed) = next_u64(&mut fields) else {
            continue;
        };
        let Some(sectors_read) = fields.nth(1).and_then(|s| s.parse::<u64>().ok()) else {
            continue;
        };
        let Some(writes_completed) = fields.nth(1).and_then(|s| s.parse::<u64>().ok()) else {
            continue;
        };
        let Some(sectors_written) = fields.nth(1).and_then(|s| s.parse::<u64>().ok()) else {
            continue;
        };
        let Some(time_io_ms) = fields.nth(2).and_then(|s| s.parse::<u64>().ok()) else {
            continue;
        };
        out.push(DiskRaw {
            name: name.to_owned(),
            reads_completed,
            sectors_read,
            writes_completed,
            sectors_written,
            time_io_ms,
        });
    }
    out
}
