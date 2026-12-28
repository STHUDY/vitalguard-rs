export interface RuntimeStatus {
  schema_version: number;
  updated_at_unix_ms: number;
  daemon: DaemonStatus;
  system: SystemStatus;
  survival: SurvivalStatus;
  protected_cgroups: string[];
  protection: ProtectionStatus[];
  protected_limits: ProtectedLimitStatus[];
  offenders: OffenderStatus[];
  applied_limits: AppliedLimitStatus[];
  configured_processes: string[];
  managed_processes: string[];
}

export interface ProcessInfoStatus {
  pid: number;
  comm: string;
  exe: string | null;
  uid: number;
  cgroup: string;
  kind: "critical" | "throttle_group" | "isolate_pid" | "skip" | string;
}

export interface ProcessesEnvelope {
  path: string;
  exists: boolean;
  processes: ProcessInfoStatus[];
  error: string | null;
}

export interface MutationEnvelope {
  path: string;
  ok: boolean;
  message: string | null;
  error: string | null;
}

export interface DaemonStatus {
  pid: number;
  started_at_unix_ms: number;
  dry_run: boolean;
  interval_ms: number;
  socket: string;
  gui_config_path: string;
  config_files: string[];
}

export interface SystemStatus {
  mem_total_kb: number;
  mem_available_kb: number;
  mem_free_kb: number;
  dirty_kb: number;
  writeback_kb: number;
  swap_total_kb: number;
  swap_free_kb: number;
  io_psi_some_avg10: number;
  io_psi_full_avg10: number;
  cpu_psi_some_avg10: number | null;
  cpu_psi_full_avg10: number | null;
  memory_psi_some_avg10: number | null;
  memory_psi_full_avg10: number | null;
  devices: DeviceStatus[];
}

export interface DeviceStatus {
  id: string;
  name: string | null;
  mountpoints: string[];
  rotational: boolean | null;
}

export interface SurvivalStatus {
  state: "idle" | "active" | string;
  reasons: string[];
  active_since_unix_ms: number | null;
  rearm_remaining_secs: number;
  enabled: boolean;
}

export interface IoLimitStatus {
  read_bps: number;
  write_bps: number;
  read_iops: number;
  write_iops: number;
}

export interface ProtectionStatus {
  cgroup: string;
  cpu_weight: number;
  memory_low_bytes: number;
}

export interface CpuMaxStatus {
  quota_usec: number;
  period_usec: number;
}

export interface ProtectedLimitStatus {
  cgroup: string;
  cpu_max: CpuMaxStatus | null;
  memory_high_bytes: number | null;
  memory_max_bytes: number | null;
  io: IoLimitStatus | null;
}

export interface OffenderStatus {
  cgroup: string;
  cpu_quota_usec: number;
  cpu_period_usec: number;
  memory_high_bytes: number;
  memory_max_bytes: number | null;
  io: IoLimitStatus | null;
}

export interface AppliedLimitStatus {
  cgroup: string;
  file: string;
  current: string;
  original: string;
}

export interface HistoryEvent {
  kind: "event";
  ts: number;
  event: string;
  state: string;
  reasons?: string[];
  offenders?: string[];
  message?: string | null;
}

export interface HistorySample {
  kind: "sample";
  ts: number;
  state: string;
  cpu_psi_some_avg10: number | null;
  memory_psi_some_avg10: number | null;
  io_psi_some_avg10: number;
  mem_available_kb: number;
  mem_total_kb: number;
  protected_cgroups: number;
  offenders: number;
  applied_limits: number;
}

export type HistoryRecord = HistoryEvent | HistorySample;

export interface StatusEnvelope {
  path: string;
  exists: boolean;
  data: RuntimeStatus | null;
  error: string | null;
}

export interface HistoryEnvelope {
  path: string;
  exists: boolean;
  records: HistoryRecord[];
  error: string | null;
}
