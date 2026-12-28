export function formatBytes(bytes: number | null | undefined): string {
  if (bytes === null || bytes === undefined || !Number.isFinite(bytes)) return "—";
  const abs = Math.abs(bytes);
  if (abs >= 1024 ** 3) return `${(bytes / 1024 ** 3).toFixed(2)} GiB`;
  if (abs >= 1024 ** 2) return `${(bytes / 1024 ** 2).toFixed(1)} MiB`;
  if (abs >= 1024) return `${(bytes / 1024).toFixed(1)} KiB`;
  return `${Math.round(bytes)} B`;
}

export function formatKiB(kb: number | null | undefined): string {
  if (kb === null || kb === undefined || !Number.isFinite(kb)) return "—";
  return formatBytes(kb * 1024);
}

export function formatRate(bps: number | null | undefined): string {
  if (bps === null || bps === undefined || !Number.isFinite(bps)) return "—";
  const abs = Math.abs(bps);
  if (abs >= 1024 ** 3) return `${(bps / 1024 ** 3).toFixed(2)} GiB/s`;
  if (abs >= 1024 ** 2) return `${(bps / 1024 ** 2).toFixed(1)} MiB/s`;
  if (abs >= 1024) return `${(bps / 1024).toFixed(1)} KiB/s`;
  return `${Math.round(bps)} B/s`;
}

export function formatPressure(value: number | null | undefined): string {
  if (value === null || value === undefined || !Number.isFinite(value)) return "—";
  return `${value.toFixed(2)}%`;
}

export function formatClock(ts: number | null | undefined): string {
  if (!ts) return "—";
  const d = new Date(ts);
  const pad = (n: number) => String(n).padStart(2, "0");
  return `${pad(d.getHours())}:${pad(d.getMinutes())}:${pad(d.getSeconds())}`;
}

export function formatDateTime(ts: number | null | undefined): string {
  if (!ts) return "—";
  const d = new Date(ts);
  const pad = (n: number) => String(n).padStart(2, "0");
  return `${d.getMonth() + 1}-${pad(d.getDate())} ${pad(d.getHours())}:${pad(d.getMinutes())}:${pad(d.getSeconds())}`;
}

export function formatDuration(secs: number | null | undefined): string {
  if (secs === null || secs === undefined || !Number.isFinite(secs) || secs <= 0) return "—";
  const s = Math.floor(secs);
  if (s < 60) return `${s} 秒`;
  const m = Math.floor(s / 60);
  if (m < 60) return `${m} 分 ${s % 60} 秒`;
  const h = Math.floor(m / 60);
  return `${h} 小时 ${m % 60} 分`;
}

export function formatRelative(ts: number, now: number): string {
  const diff = Math.max(0, Math.floor((now - ts) / 1000));
  if (diff < 2) return "刚刚";
  if (diff < 60) return `${diff} 秒前`;
  if (diff < 3600) return `${Math.floor(diff / 60)} 分钟前`;
  return `${Math.floor(diff / 3600)} 小时前`;
}

export function formatCpuQuota(quotaUsec: number, periodUsec: number): string {
  if (!periodUsec) return "—";
  const cores = quotaUsec / periodUsec;
  if (cores >= 1) return `${cores.toFixed(2)} 核`;
  return `${Math.round(cores * 100)}% 单核`;
}

export function formatCpuMaxRaw(value: string): string {
  const parts = value.trim().split(/\s+/);
  if (parts.length >= 2 && parts[0] !== "max") {
    const q = Number(parts[0]);
    const p = Number(parts[1]);
    if (Number.isFinite(q) && Number.isFinite(p) && p > 0) {
      return `${value.trim()}（${formatCpuQuota(q, p)}）`;
    }
  }
  return value.trim();
}

export function formatLimitValue(file: string, value: string): string {
  const v = value.trim();
  if (!v || v === "max") return "max";
  if (file === "cpu.max") return formatCpuMaxRaw(v);
  if (file === "memory.high" || file === "memory.max" || file === "memory.low") {
    const n = Number(v);
    if (Number.isFinite(n)) return formatBytes(n);
  }
  return v;
}

export function formatIoLimit(io: {
  read_bps: number;
  write_bps: number;
  read_iops: number;
  write_iops: number;
} | null): string {
  if (!io) return "未限制";
  return `读 ${formatRate(io.read_bps)} / ${io.read_iops} IOPS · 写 ${formatRate(io.write_bps)} / ${io.write_iops} IOPS`;
}

export function shortCgroup(path: string): string {
  const parts = path.split("/").filter(Boolean);
  if (parts.length <= 2) return path;
  return "…/" + parts.slice(-2).join("/");
}

export function eventLabel(event: string): string {
  switch (event) {
    case "daemon_started":
      return "守护进程启动";
    case "daemon_stopped":
      return "守护进程停止";
    case "engaged":
      return "进入保活并施加限制";
    case "released":
      return "退出保活并还原限制";
    case "targets_changed":
      return "限制对象发生变化";
    default:
      return event;
  }
}

export function eventTone(event: string): string {
  switch (event) {
    case "engaged":
      return "amber";
    case "released":
      return "green";
    case "targets_changed":
      return "cyan";
    case "daemon_started":
    case "daemon_stopped":
      return "slate";
    default:
      return "slate";
  }
}
