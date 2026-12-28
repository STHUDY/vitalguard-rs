<script lang="ts">
  import { onMount } from "svelte";
  import Overview from "./lib/Overview.svelte";
  import Limits from "./lib/Limits.svelte";
  import History from "./lib/History.svelte";
  import Processes from "./lib/Processes.svelte";
  import { fetchHistory, fetchProcesses, fetchStatus } from "./lib/api";
  import { formatClock, formatRelative } from "./lib/format";
  import type {
    HistoryEnvelope,
    HistoryEvent,
    HistoryRecord,
    ProcessInfoStatus,
    RuntimeStatus,
    StatusEnvelope,
  } from "./lib/types";

  type Tab = "overview" | "limits" | "processes" | "history";

  let tab: Tab = "overview";
  let statusEnvelope: StatusEnvelope | null = null;
  let historyEnvelope: HistoryEnvelope | null = null;
  let status: RuntimeStatus | null = null;
  let history: HistoryRecord[] = [];
  let processes: ProcessInfoStatus[] = [];
  let now = Date.now();
  let loading = true;
  let refreshing = false;

  let statusTimer: number | undefined;
  let historyTimer: number | undefined;
  let processTimer: number | undefined;
  let clockTimer: number | undefined;

  async function refreshStatus() {
    const result = await fetchStatus();
    statusEnvelope = result;
    status = result.data;
  }

  async function refreshHistory() {
    const result = await fetchHistory(4000);
    historyEnvelope = result;
    history = result.records;
  }

  async function refreshProcesses() {
    const result = await fetchProcesses();
    processes = result.processes;
  }

  async function refreshAll() {
    if (refreshing) return;
    refreshing = true;
    try {
      await Promise.all([refreshStatus(), refreshHistory(), refreshProcesses()]);
    } finally {
      refreshing = false;
      loading = false;
    }
  }

  function selectTab(next: Tab) {
    tab = next;
    if (next === "processes") refreshProcesses();
    if (next === "history") refreshHistory();
  }

  onMount(() => {
    refreshAll();
    statusTimer = window.setInterval(() => {
      if (!document.hidden) refreshStatus();
    }, 1000);
    // History/process lists are only polled while their page is visible; this
    // avoids large JSON payload reparses and unnecessary redraws on slow
    // software-rendered WebKitGTK.
    historyTimer = window.setInterval(() => {
      if (!document.hidden && tab === "history") refreshHistory();
    }, 10000);
    processTimer = window.setInterval(() => {
      if (!document.hidden && tab === "processes") refreshProcesses();
    }, 10000);
    clockTimer = window.setInterval(() => (now = Date.now()), 1000);
    return () => {
      window.clearInterval(statusTimer);
      window.clearInterval(historyTimer);
      window.clearInterval(processTimer);
      window.clearInterval(clockTimer);
    };
  });

  $: events = history.filter((r): r is HistoryEvent => r.kind === "event");
  $: effectiveInterval = status?.daemon.interval_ms || 1000;
  $: staleMs = status ? Math.max(0, now - status.updated_at_unix_ms) : 0;
  $: online = !!status && staleMs < Math.max(3000, effectiveInterval * 3);
  $: state = status?.survival.state ?? "idle";
  $: active = state === "active";
  $: apiError = statusEnvelope?.error || historyEnvelope?.error || "";
  $: statusPath = statusEnvelope?.path || "/run/vitalguard-rs.sock";

  const tabs: { id: Tab; label: string; hint: string }[] = [
    { id: "overview", label: "总览", hint: "保活状态与系统压力" },
    { id: "limits", label: "当前限制", hint: "已施加的 cgroup 限制" },
    { id: "processes", label: "保活进程", hint: "选择要保护的进程" },
    { id: "history", label: "历史记录", hint: "事件时间线与趋势" },
  ];

  $: pageTitle =
    tab === "overview"
      ? "运行总览"
      : tab === "limits"
        ? "当前限制"
        : tab === "processes"
          ? "保活进程"
          : "历史记录";
  $: pageSubtitle =
    tab === "overview"
      ? "实时观察系统压力与保活状态"
      : tab === "limits"
        ? "查看保活模式实际写入的资源限制"
        : tab === "processes"
          ? "配置并选择需要保护的关键进程（由 daemon 写入系统配置）"
          : "回顾触发事件与资源压力变化";
</script>

<div class="app-shell">
  <aside class="sidebar">
    <div class="brand">
      <div class="brand-mark" aria-hidden="true">
        <svg viewBox="0 0 24 24" fill="none" stroke="currentColor" stroke-width="1.8">
          <path d="M12 3 4.5 6v5.5c0 4.4 3 8.2 7.5 9.5 4.5-1.3 7.5-5.1 7.5-9.5V6L12 3Z" />
          <path d="m8.5 12 2.3 2.3 4.7-4.8" />
        </svg>
      </div>
      <div>
        <div class="brand-name">vitalguard-rs</div>
        <div class="brand-sub">Desktop GUI</div>
      </div>
    </div>

    <nav class="nav">
      {#each tabs as item}
        <button
          class:active={tab === item.id}
          class="nav-item"
          on:click={() => selectTab(item.id)}
        >
          <span class="nav-icon" aria-hidden="true">
            {#if item.id === "overview"}
              <svg viewBox="0 0 24 24" fill="none" stroke="currentColor" stroke-width="1.8">
                <rect x="3" y="3" width="7" height="7" rx="1.5" />
                <rect x="14" y="3" width="7" height="7" rx="1.5" />
                <rect x="3" y="14" width="7" height="7" rx="1.5" />
                <rect x="14" y="14" width="7" height="7" rx="1.5" />
              </svg>
            {:else if item.id === "limits"}
              <svg viewBox="0 0 24 24" fill="none" stroke="currentColor" stroke-width="1.8">
                <path d="M4 7h10M18 7h2M4 17h2M10 17h10" />
                <circle cx="16" cy="7" r="2" />
                <circle cx="8" cy="17" r="2" />
              </svg>
            {:else if item.id === "processes"}
              <svg viewBox="0 0 24 24" fill="none" stroke="currentColor" stroke-width="1.8">
                <path d="M12 3 4.5 6v5.5c0 4.4 3 8.2 7.5 9.5 4.5-1.3 7.5-5.1 7.5-9.5V6L12 3Z" />
                <path d="m8.5 12 2.3 2.3 4.7-4.8" />
              </svg>
            {:else}
              <svg viewBox="0 0 24 24" fill="none" stroke="currentColor" stroke-width="1.8">
                <path d="M4 19V5M4 19h16" />
                <path d="m7 15 3-4 3 2 4-6 3 3" />
              </svg>
            {/if}
          </span>
          <span class="nav-text">
            <span class="nav-label">{item.label}</span>
            <span class="nav-hint">{item.hint}</span>
          </span>
        </button>
      {/each}
    </nav>

    <div class="sidebar-footer">
      <div class="footer-card">
        <div class="footer-kicker">OPEN SOURCE</div>
        <div class="footer-title">Apache-2.0</div>
        <div class="footer-link">github.com/STHUDY/vitalguard-rs</div>
      </div>
      <div class="version-row">
        <span>vitalguard-rs-gui</span>
        <span class="mono">v0.1.2</span>
      </div>
    </div>
  </aside>

  <div class="main-area">
    <header class="topbar">
      <div>
        <h1>{pageTitle}</h1>
        <p>{pageSubtitle}</p>
      </div>
      <div class="topbar-right">
        <div class:online class:offline={!online && !!status} class:no-data={!status} class="status-pill">
          <span class="dot"></span>
          {#if !status}
            未检测到守护进程
          {:else if online}
            守护进程在线
          {:else}
            数据已过期
          {/if}
        </div>
        <button class="refresh-btn" class:spinning={refreshing} on:click={refreshAll} title="立即刷新">
          <svg viewBox="0 0 24 24" fill="none" stroke="currentColor" stroke-width="1.9">
            <path d="M20 11a8 8 0 1 0-2.3 6.3" />
            <path d="M20 4v7h-7" />
          </svg>
          刷新
        </button>
      </div>
    </header>

    {#if loading && !status}
      <div class="center-state">
        <div class="spinner"></div>
        <p>正在读取守护进程遥测数据…</p>
      </div>
    {:else}
      {#if apiError}
        <div class="banner banner-error">
          <strong>读取数据失败：</strong>{apiError}
        </div>
      {/if}
      {#if status && !online}
        <div class="banner banner-warn">
          状态文件已 {Math.round(staleMs / 1000)} 秒未更新，守护进程可能已停止；当前显示的是最后一次快照。
        </div>
      {/if}

      <main class="content">
        {#if tab === "overview"}
          <Overview {status} {events} {online} {now} {statusPath} />
        {:else if tab === "limits"}
          <Limits {status} {online} />
        {:else if tab === "processes"}
          <Processes {status} {processes} onSaved={refreshAll} />
        {:else}
          <History {history} socketPath={statusPath} {status} />
        {/if}
      </main>
    {/if}

    <footer class="statusbar">
      <span class="mono">IPC Socket: {statusPath}</span>
      {#if status}
        <span class="sep">·</span>
        <span>PID {status.daemon.pid}</span>
        <span class="sep">·</span>
        <span>更新于 {formatClock(status.updated_at_unix_ms)}（{formatRelative(status.updated_at_unix_ms, now)}）</span>
        <span class="sep">·</span>
        <span>采样间隔 {status.daemon.interval_ms} ms</span>
      {/if}
      <span class="spacer"></span>
      {#if status}
        <span class:live={active} class="mini-state">
          {active ? "● 保活中" : "● 空闲"}
        </span>
      {/if}
    </footer>
  </div>
</div>
