import { invoke } from "@tauri-apps/api/core";
import type {
  HistoryEnvelope,
  HistoryRecord,
  MutationEnvelope,
  ProcessesEnvelope,
  ProcessInfoStatus,
  RuntimeStatus,
  StatusEnvelope,
} from "./types";

export async function fetchStatus(): Promise<StatusEnvelope> {
  try {
    const payload = await invoke<Omit<StatusEnvelope, "data"> & { data: RuntimeStatus | null }>(
      "get_status",
    );
    return payload;
  } catch (e) {
    return {
      path: "/run/vitalguard-rs.sock",
      exists: false,
      data: null,
      error: `无法调用后端: ${String(e)}`,
    };
  }
}

export async function fetchHistory(limit = 8000): Promise<HistoryEnvelope> {
  try {
    const payload = await invoke<{
      path: string;
      exists: boolean;
      records: HistoryRecord[];
      error: string | null;
    }>("get_history", { limit });
    return payload;
  } catch (e) {
    return {
      path: "/run/vitalguard-rs.sock",
      exists: false,
      records: [],
      error: `无法调用后端: ${String(e)}`,
    };
  }
}

export async function fetchProcesses(): Promise<ProcessesEnvelope> {
  try {
    const payload = await invoke<{
      path: string;
      exists: boolean;
      processes: ProcessInfoStatus[];
      error: string | null;
    }>("get_processes");
    return payload;
  } catch (e) {
    return {
      path: "/run/vitalguard-rs.sock",
      exists: false,
      processes: [],
      error: `无法调用后端: ${String(e)}`,
    };
  }
}

export async function saveProtectedProcesses(processes: string[]): Promise<MutationEnvelope> {
  try {
    return await invoke<MutationEnvelope>("set_protected_processes", { processes });
  } catch (e) {
    return {
      path: "/run/vitalguard-rs.sock",
      ok: false,
      message: null,
      error: `无法调用后端: ${String(e)}`,
    };
  }
}
