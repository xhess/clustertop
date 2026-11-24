//! Pure delta computation between two consecutive [`RawTick`]s.

use ct_proto::{
    CoreSample, CpuJiffies, CpuModes, CpuRaw, CpuSample, DiskRaw, DiskSample, MemRaw, MemSample,
    NetIfaceRaw, NetIfaceSample, NodeSample, RawTick,
};

const SECTOR_BYTES: f64 = 512.0;

#[allow(clippy::cast_precision_loss)]
const fn u64_to_f64(v: u64) -> f64 {
    v as f64
}

fn pct(part: u64, total: u64) -> f64 {
    if total == 0 {
        0.0
    } else {
        (u64_to_f64(part) / u64_to_f64(total) * 100.0).clamp(0.0, 100.0)
    }
}

pub(crate) fn rate(prev: u64, cur: u64, dt_secs: f64) -> f64 {
    if dt_secs <= 0.0 {
        0.0
    } else {
        u64_to_f64(cur.saturating_sub(prev)) / dt_secs
    }
}

/// Computes a [`NodeSample`] from two consecutive [`RawTick`]s using the node's
/// own uptime for elapsed time.
///
/// Handles counter wraps (`saturating_sub`), node reboots (uptime decrease resets
/// rates/percentages to zero), CPU hotplug (new cores start at `0.0%`), and
/// appearing/disappearing network interfaces or block devices.
#[must_use]
pub fn delta(prev: &RawTick, cur: &RawTick) -> NodeSample {
    let dt = cur.uptime_secs - prev.uptime_secs;
    let rebooted = cur.uptime_secs < prev.uptime_secs;
    let interval_secs = if !rebooted && dt > 0.0 { dt } else { 0.0 };

    let cpu = cur.cpu.as_ref().map(|cur_cpu| {
        if rebooted || interval_secs <= 0.0 {
            zero_cpu_sample(cur_cpu)
        } else if let Some(prev_cpu) = prev.cpu.as_ref() {
            compute_cpu_sample(prev_cpu, cur_cpu)
        } else {
            zero_cpu_sample(cur_cpu)
        }
    });

    let mem = cur.mem.as_ref().map(compute_mem_sample);

    let net = cur
        .net
        .iter()
        .enumerate()
        .map(|(idx, cur_iface)| {
            let prev_iface = if rebooted || interval_secs <= 0.0 {
                None
            } else {
                prev.net
                    .get(idx)
                    .filter(|p| p.name == cur_iface.name)
                    .or_else(|| prev.net.iter().find(|p| p.name == cur_iface.name))
            };
            compute_net_sample(prev_iface, cur_iface, interval_secs)
        })
        .collect();

    let disks = cur
        .disks
        .iter()
        .enumerate()
        .map(|(idx, cur_disk)| {
            let prev_disk = if rebooted || interval_secs <= 0.0 {
                None
            } else {
                prev.disks
                    .get(idx)
                    .filter(|p| p.name == cur_disk.name)
                    .or_else(|| prev.disks.iter().find(|p| p.name == cur_disk.name))
            };
            compute_disk_sample(prev_disk, cur_disk, interval_secs)
        })
        .collect();

    NodeSample {
        timestamp_ms: 0,
        uptime_secs: cur.uptime_secs,
        interval_secs,
        rebooted,
        cpu,
        mem,
        loadavg: cur.loadavg,
        net,
        disks,
        kernel: cur.kernel.clone(),
    }
}

fn zero_cpu_sample(cur: &CpuRaw) -> CpuSample {
    CpuSample {
        total_pct: 0.0,
        user_pct: 0.0,
        system_pct: 0.0,
        iowait_pct: 0.0,
        modes: CpuModes::default(),
        cores: cur
            .cores
            .iter()
            .map(|c| CoreSample {
                id: c.id,
                total_pct: 0.0,
            })
            .collect(),
    }
}

fn jiffies_delta(prev: CpuJiffies, cur: CpuJiffies) -> CpuJiffies {
    CpuJiffies {
        user: cur.user.saturating_sub(prev.user),
        nice: cur.nice.saturating_sub(prev.nice),
        system: cur.system.saturating_sub(prev.system),
        idle: cur.idle.saturating_sub(prev.idle),
        iowait: cur.iowait.saturating_sub(prev.iowait),
        irq: cur.irq.saturating_sub(prev.irq),
        softirq: cur.softirq.saturating_sub(prev.softirq),
        steal: cur.steal.saturating_sub(prev.steal),
    }
}

/// Per-mode shares of the total CPU time in the jiffy delta `d`.
fn cpu_modes(d: CpuJiffies) -> CpuModes {
    let total = d.total();
    CpuModes {
        user: pct(d.user, total),
        nice: pct(d.nice, total),
        system: pct(d.system, total),
        iowait: pct(d.iowait, total),
        irq: pct(d.irq.saturating_add(d.softirq), total),
        steal: pct(d.steal, total),
    }
}

fn compute_cpu_sample(prev: &CpuRaw, cur: &CpuRaw) -> CpuSample {
    let d = jiffies_delta(prev.total, cur.total);
    let total = d.total();

    let cores = cur
        .cores
        .iter()
        .enumerate()
        .map(|(idx, cur_core)| {
            let total_pct = prev
                .cores
                .get(idx)
                .filter(|p| p.id == cur_core.id)
                .or_else(|| prev.cores.iter().find(|p| p.id == cur_core.id))
                .map_or(0.0, |prev_core| {
                    let cd = jiffies_delta(prev_core.jiffies, cur_core.jiffies);
                    pct(cd.active(), cd.total())
                });
            CoreSample {
                id: cur_core.id,
                total_pct,
            }
        })
        .collect();

    CpuSample {
        total_pct: pct(d.active(), total),
        user_pct: pct(d.user.saturating_add(d.nice), total),
        system_pct: pct(
            d.system.saturating_add(d.irq).saturating_add(d.softirq),
            total,
        ),
        iowait_pct: pct(d.iowait, total),
        modes: cpu_modes(d),
        cores,
    }
}

fn compute_mem_sample(mem: &MemRaw) -> MemSample {
    let available_bytes = mem.available_bytes.unwrap_or_else(|| {
        mem.free_bytes
            .saturating_add(mem.buffers_bytes)
            .saturating_add(mem.cached_bytes)
            .min(mem.total_bytes)
    });
    let used_bytes = mem.total_bytes.saturating_sub(available_bytes);
    let swap_used_bytes = mem.swap_total_bytes.saturating_sub(mem.swap_free_bytes);

    MemSample {
        total_bytes: mem.total_bytes,
        used_bytes,
        available_bytes,
        swap_total_bytes: mem.swap_total_bytes,
        swap_used_bytes,
    }
}

pub(crate) fn compute_net_sample(
    prev: Option<&NetIfaceRaw>,
    cur: &NetIfaceRaw,
    dt_secs: f64,
) -> NetIfaceSample {
    let Some(prev) = prev else {
        return NetIfaceSample {
            name: cur.name.clone(),
            rx_bytes_per_sec: 0.0,
            tx_bytes_per_sec: 0.0,
            rx_packets_per_sec: 0.0,
            tx_packets_per_sec: 0.0,
            rx_errs_per_sec: 0.0,
            tx_errs_per_sec: 0.0,
        };
    };

    NetIfaceSample {
        name: cur.name.clone(),
        rx_bytes_per_sec: rate(prev.rx_bytes, cur.rx_bytes, dt_secs),
        tx_bytes_per_sec: rate(prev.tx_bytes, cur.tx_bytes, dt_secs),
        rx_packets_per_sec: rate(prev.rx_packets, cur.rx_packets, dt_secs),
        tx_packets_per_sec: rate(prev.tx_packets, cur.tx_packets, dt_secs),
        rx_errs_per_sec: rate(prev.rx_errs, cur.rx_errs, dt_secs),
        tx_errs_per_sec: rate(prev.tx_errs, cur.tx_errs, dt_secs),
    }
}

fn compute_disk_sample(prev: Option<&DiskRaw>, cur: &DiskRaw, dt_secs: f64) -> DiskSample {
    let Some(prev) = prev else {
        return DiskSample {
            name: cur.name.clone(),
            read_bytes_per_sec: 0.0,
            write_bytes_per_sec: 0.0,
            reads_per_sec: 0.0,
            writes_per_sec: 0.0,
            util_pct: 0.0,
        };
    };

    DiskSample {
        name: cur.name.clone(),
        read_bytes_per_sec: rate(prev.sectors_read, cur.sectors_read, dt_secs) * SECTOR_BYTES,
        write_bytes_per_sec: rate(prev.sectors_written, cur.sectors_written, dt_secs)
            * SECTOR_BYTES,
        reads_per_sec: rate(prev.reads_completed, cur.reads_completed, dt_secs),
        writes_per_sec: rate(prev.writes_completed, cur.writes_completed, dt_secs),
        util_pct: (rate(prev.time_io_ms, cur.time_io_ms, dt_secs) / 10.0).clamp(0.0, 100.0),
    }
}
