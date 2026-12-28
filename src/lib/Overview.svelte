<script lang="ts">
  import {
    eventLabel,
    eventTone,
    formatBytes,
    formatClock,
    formatDuration,
    formatKiB,
    formatPressure,
    formatRelative,
  } from "./format";
  import type { HistoryEvent, RuntimeStatus } from "./types";

  export let status: RuntimeStatus | null;
  export let events: HistoryEvent[];
  export let online: boolean;
  export let now: number;
  export let statusPath: string;
  export let historyPath: string;

  $: active = status?.survival.state === "active";
  $: memTotal = status?.system.mem_total_kb ?? 0;
  $: memAvail = status?.system.mem_available_kb ?? 0;
  $: availPct = memTotal > 0 ? Math.min(100, (memAvail / memTotal) * 100) : 0;
  $: usedPct = memTotal > 0 ? Math.max(0, Math.min(100, 100 - availPct)) : 0;
  $: memTone = availPct < 10 ? "red" : availPct < 20 ? "amber" : "green";
  $: cpuPsi = status?.system.cpu_psi_some_avg10 ?? null;
  $: memPsi = status?.system.memory_psi_some_avg10 ?? null;
  $: ioPsi = status?.system.io_psi_some_avg10 ?? null;
  $: totalPressure = status?.survival.reasons ?? [];
  $: activeDuration = status?.survival.active_since_unix_ms
    ? Math.max(0, (now - status.survival.active_since_unix_ms) / 1000)
    : null;
  $: recentEvents = events.slice(-6).reverse();
  $: clusters = [
    { label: "CPU PSI (some avg10)", value: cpuPsi, tone: "cyan" },
    { label: "内存 PSI (some avg10)", value: memPsi, tone: "violet" },
    { label: "I/O PSI (some avg10)", value: ioPsi, tone: "amber" },
  ];
  $: clamp = (v: number | null) => Math.max(0, Math.min(100, v ?? 0));
</script>

{#if !status}
  <div class="empty-state">
    <div class="empty-icon">
      <svg viewBox="0 0 24 24" fill="none" stroke="currentColor" stroke-width="1.6">
        <path d="M12 3 4.5 6v5.5c0 4.4 3 8.2 7.5 9.5 4.5-1.3 7.5-5.1 7.5-9.5V6L12 3Z" />
        <path d="M12 8v4M12 15.5v.1" />
      </svg>
    </div>
    <h2>还没有收到守护进程的遥测数据</h2>
    <p>
      请确认 <code>vitalguard-rs.service</code> 正在运行。GUI 读取守护进程每 tick 写出的只读状态文件，不需要 root 权限。
    </p>
    <p style="margin-top: 10px">
      <code>sudo systemctl start vitalguard-rs</code>
    </p>
    <p style="margin-top: 14px; font-size: 11.5px; color: #6e819f">
      状态文件：{statusPath}<br />历史文件：{historyPath}
    </p>
  </div>
{:else}
  <div class="stack">
    <section class:active class="hero-card">
      <div class="hero-main">
        <div class="hero-icon">
          {#if active}
            <svg viewBox="0 0 24 24" fill="none" stroke="currentColor" stroke-width="1.8">
              <path d="M12 3 4.5 6v5.5c0 4.4 3 8.2 7.5 9.5 4.5-1.3 7.5-5.1 7.5-9.5V6L12 3Z" />
              <path d="M12 8v4M12 15.5v.1" />
            </svg>
          {:else}
            <svg viewBox="0 0 24 24" fill="none" stroke="currentColor" stroke-width="1.8">
              <path d="M12 3 4.5 6v5.5c0 4.4 3 8.2 7.5 9.5 4.5-1.3 7.5-5.1 7.5-9.5V6L12 3Z" />
              <path d="m8.5 12 2.3 2.3 4.7-4.8" />
            </svg>
          {/if}
        </div>
        <div>
          <div class="hero-kicker">SURVIVAL GUARD · {active ? "ACTIVE" : "IDLE"}</div>
          <div class="hero-title">{active ? "保活模式运行中" : "系统空闲，保护待命"}</div>
          <div class="hero-desc">
            {#if active}
              检测到资源压力，正在保护关键服务并限制重负载任务；压力消失后会自动还原。
            {:else if totalPressure.length > 0}
              检测到压力信号，正在等待连续采样确认（{status.survival.reasons.join("、")}）。
            {:else}
              当前没有触发保活；守护进程持续观察系统压力，一旦达到阈值会自动介入。
            {/if}
          </div>
          {#if active && totalPressure.length > 0}
            <div class="chips">
              {#each totalPressure as reason}
                <span class="chip amber mono">{reason}</span>
              {/each}
            </div>
          {/if}
        </div>
      </div>
      <div class="hero-meta">
        <div>
          <strong>{active ? "已持续 " + formatDuration(activeDuration) : "最近状态"}</strong>
        </div>
        <div>
          {#if status.survival.rearm_remaining_secs > 0 && !active}
            重新触发冷却：{status.survival.rearm_remaining_secs} 秒
          {:else}
            最后更新 {formatClock(status.updated_at_unix_ms)}（{formatRelative(status.updated_at_unix_ms, now)}）
          {/if}
        </div>
        <div>PID {status.daemon.pid} · 采样间隔 {status.daemon.interval_ms} ms</div>
        {#if !online}
          <span class="chip red">数据过期</span>
        {/if}
      </div>
    </section>

    <section class="grid-cards">
      <div class="stat-card">
        <div class="stat-label">
          <span>可用内存</span>
          <span class="badge {memTone}">MemAvailable</span>
        </div>
        <div class="stat-value">{formatKiB(memAvail)}</div>
        <div class="stat-sub">总计 {formatKiB(memTotal)} · 已用 {usedPct.toFixed(1)}%</div>
        <div class="progress {memTone}"><span style={`width: ${availPct}%`}></span></div>
      </div>

      <div class="stat-card">
        <div class="stat-label">
          <span>CPU 压力</span>
          <span class="badge cyan">some avg10</span>
        </div>
        <div class="stat-value">{formatPressure(cpuPsi)}</div>
        <div class="stat-sub">CPU PSI 停顿比例（越高表示等待 CPU 越明显）</div>
        <div class="progress"><span style={`width: ${clamp(cpuPsi)}%`}></span></div>
      </div>

      <div class="stat-card">
        <div class="stat-label">
          <span>I/O 压力</span>
          <span class="badge amber">some avg10</span>
        </div>
        <div class="stat-value">{formatPressure(ioPsi)}</div>
        <div class="stat-sub">内存压力 PSI：{formatPressure(memPsi)}</div>
        <div class="progress amber"><span style={`width: ${clamp(ioPsi)}%`}></span></div>
      </div>

      <div class="stat-card">
        <div class="stat-label">
          <span>当前限制</span>
          <span class="badge violet">cgroup</span>
        </div>
        <div class="stat-value">{status.applied_limits.length}<small>项已施加</small></div>
        <div class="stat-sub">
          {status.offenders.length} 个 offender · {status.protected_cgroups.length} 个受保护 cgroup
        </div>
        <div class="progress green"><span style={`width: ${active ? 100 : 0}%`}></span></div>
      </div>
    </section>

    <section class="grid-two">
      <div class="card">
        <div class="card-head">
          <div>
            <div class="card-title">系统压力信号</div>
            <div class="card-sub">some avg10 表示至少一个任务因资源等待而停顿的时间比例</div>
          </div>
        </div>
        <div class="pressure-list">
          {#each clusters as item}
            <div class="pressure-row">
              <div class="pressure-head">
                <span>{item.label}</span>
                <span>{formatPressure(item.value)}</span>
              </div>
              <div class="progress">
                <span style={`width: ${clamp(item.value)}%`}></span>
              </div>
            </div>
          {/each}
        </div>
        <div style="margin-top: 16px" class="callout">
          <span>
            保活触发主要依据 <strong>MemAvailable 余量</strong> 和 <strong>CPU PSI</strong>；当前内存余量
            {status.system.mem_total_kb > 0 ? `占总量 ${availPct.toFixed(1)}%` : "未知"}。
          </span>
        </div>
      </div>

      <div class="card">
        <div class="card-head">
          <div>
            <div class="card-title">设备与保护概况</div>
            <div class="card-sub">块设备、写回指标与保护对象数量</div>
          </div>
        </div>
        <div class="device-list">
          {#if status.system.devices.length === 0}
            <div class="empty-inline">未解析到受管块设备</div>
          {:else}
            {#each status.system.devices as dev}
              <div class="device-row">
                <div>
                  <div class="name">{dev.name ?? dev.id}</div>
                  <div class="meta">{dev.id} · 挂载 {dev.mountpoints.length ? dev.mountpoints.join(", ") : "显式配置"}</div>
                </div>
                <span class="badge {dev.rotational ? "amber" : "cyan"}">
                  {dev.rotational === true ? "机械盘" : dev.rotational === false ? "固态/NVMe" : "未知"}
                </span>
              </div>
            {/each}
          {/if}
        </div>
        <div class="chips" style="margin-top: 12px">
          <span class="chip green">受保护 cgroup {status.protected_cgroups.length}</span>
          <span class="chip cyan">保护配置 {status.protection.length}</span>
          <span class="chip violet">保护性上限 {status.protected_limits.length}</span>
        </div>
        <div style="margin-top: 14px; font-size: 11.5px; color: var(--muted-2); line-height: 1.7">
          脏页 {formatBytes(status.system.dirty_kb * 1024)} · 回写 {formatBytes(status.system.writeback_kb * 1024)}<br />
          Swap 已用 {formatKiB(status.system.swap_total_kb - status.system.swap_free_kb)} / {formatKiB(status.system.swap_total_kb)}
        </div>
      </div>
    </section>

    <section class="card">
      <div class="card-head">
        <div>
          <div class="card-title">最近事件</div>
          <div class="card-sub">来自守护进程历史记录的最近 6 条状态变化</div>
        </div>
      </div>
      {#if recentEvents.length === 0}
        <div class="empty-inline">暂无历史事件（守护进程启动、触发保活、释放限制时会自动记录）</div>
      {:else}
        <div class="event-list">
          {#each recentEvents as event}
            <div class="event-row">
              <span class={`event-dot ${eventTone(event.event)}`}></span>
              <div class="event-body">
                <div class="event-top">
                  <span class="event-title">{eventLabel(event.event)}</span>
                  <span class="event-time">{formatRelative(event.ts, now)} · {formatClock(event.ts)}</span>
                </div>
                {#if event.reasons?.length}
                  <div class="event-detail">原因：{event.reasons.join("、")}</div>
                {/if}
                {#if event.offenders?.length}
                  <div class="event-detail">对象：{event.offenders.join("；")}</div>
                {/if}
              </div>
            </div>
          {/each}
        </div>
      {/if}
    </section>
  </div>
{/if}
