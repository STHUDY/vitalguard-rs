import { invoke } from "@tauri-apps/api/core";
import type { HistoryEnvelope, HistoryRecord, StatusEnvelope, RuntimeStatus } from "./types";

export async function fetchStatus(): Promise<StatusEnvelope> {
  try {
    const payload = await invoke<Omit<StatusEnvelope, "data"> & { data: RuntimeStatus | null }>(
      "get_status",
    );
    return payload;
  } catch (e) {
    return {
      path: "/run/vitalguard-rs/status.json",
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
      path: "/var/lib/vitalguard-rs/history.jsonl",
      exists: false,
      records: [],
      error: `无法调用后端: ${String(e)}`,
    };
  }
}
