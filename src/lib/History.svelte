<script lang="ts">
  import { onDestroy, onMount } from "svelte";
  import * as echarts from "echarts";
  import {
    eventLabel,
    eventTone,
    formatClock,
    formatDateTime,
    formatRelative,
  } from "./format";
  import type { HistoryEvent, HistoryRecord, HistorySample, RuntimeStatus } from "./types";

  export let history: HistoryRecord[];
  export let now: number;
  export let socketPath: string;
  export let status: RuntimeStatus | null;

  type Range = { label: string; ms: number | null };
  const ranges: Range[] = [
    { label: "15 分钟", ms: 15 * 60 * 1000 },
    { label: "1 小时", ms: 60 * 60 * 1000 },
    { label: "6 小时", ms: 6 * 60 * 60 * 1000 },
    { label: "24 小时", ms: 24 * 60 * 60 * 1000 },
    { label: "全部", ms: null },
  ];
  let rangeMs: number | null = 60 * 60 * 1000;

  let pressureEl: HTMLDivElement;
  let availabilityEl: HTMLDivElement;
  let pressureChart: echarts.ECharts | null = null;
  let availabilityChart: echarts.ECharts | null = null;
  let mounted = false;

  $: allSamples = history.filter((r): r is HistorySample => r.kind === "sample");
  $: allEvents = history.filter((r): r is HistoryEvent => r.kind === "event");
  $: latestTs = history.length
    ? history.reduce((max, r) => Math.max(max, r.ts), 0)
    : 0;
  $: referenceTs = latestTs || now;
  function inRange(ts: number): boolean {
    return rangeMs === null || ts >= referenceTs - rangeMs;
  }
  $: samplesInRange = allSamples.filter((s) => inRange(s.ts));
  $: eventsInRange = allEvents.filter((e) => inRange(e.ts));
  $: timelineEvents = eventsInRange.slice(-150).reverse();
  $: engagedCount = eventsInRange.filter((e) => e.event === "engaged").length;
  $: releasedCount = eventsInRange.filter((e) => e.event === "released").length;
  $: lastEngaged = eventsInRange.filter((e) => e.event === "engaged").slice(-1)[0] ?? null;
  $: lastReleased = eventsInRange.filter((e) => e.event === "released").slice(-1)[0] ?? null;
  $: active = status?.survival.state === "active";

  function chartBase() {
    return {
      backgroundColor: "transparent",
      animationDuration: 250,
      animationDurationUpdate: 250,
      textStyle: {
        fontFamily:
          'Inter, "Noto Sans SC", "Microsoft YaHei", system-ui, sans-serif',
      },
      grid: { left: 48, right: 46, top: 36, bottom: 28, containLabel: false },
      legend: {
        top: 0,
        left: 0,
        icon: "roundRect",
        itemWidth: 12,
        itemHeight: 6,
        itemGap: 16,
        textStyle: { color: "#8fa1bd", fontSize: 11 },
      },
      tooltip: {
        trigger: "axis",
        backgroundColor: "rgba(9, 15, 28, 0.96)",
        borderColor: "rgba(148, 163, 184, 0.24)",
        borderWidth: 1,
        padding: [9, 12],
        textStyle: { color: "#e2e8f0", fontSize: 12 },
        axisPointer: {
          type: "line",
          lineStyle: { color: "rgba(148, 163, 184, 0.35)", type: "dashed" },
        },
      },
    };
  }

  function renderCharts(samples: HistorySample[]) {
    if (!mounted || !pressureChart || !availabilityChart) return;
    if (samples.length === 0) {
      pressureChart.clear();
      availabilityChart.clear();
      return;
    }
    const ts = samples.map((s) => s.ts);
    const axisLabel = { color: "#6e819f", fontSize: 10 };
    const splitLine = { lineStyle: { color: "rgba(148, 163, 184, 0.08)" } };
    const axisLine = { lineStyle: { color: "rgba(148, 163, 184, 0.18)" } };

    pressureChart.setOption(
      {
        ...chartBase(),
        grid: { left: 46, right: 18, top: 34, bottom: 26 },
        xAxis: {
          type: "time",
          boundaryGap: false,
          axisLine,
          axisTick: { show: false },
          axisLabel: { ...axisLabel, hideOverlap: true },
          splitLine: { show: false },
        },
        yAxis: {
          type: "value",
          min: 0,
          max: 100,
          axisLabel: { ...axisLabel, formatter: "{value}%" },
          splitLine,
        },
        series: [
          {
            name: "CPU PSI",
            type: "line",
            smooth: 0.25,
            showSymbol: false,
            connectNulls: true,
            data: samples.map((s) => [s.ts, s.cpu_psi_some_avg10 ?? 0]),
            lineStyle: { width: 2, color: "#38bdf8" },
            itemStyle: { color: "#38bdf8" },
            areaStyle: { color: "rgba(56, 189, 248, 0.10)" },
          },
          {
            name: "内存 PSI",
            type: "line",
            smooth: 0.25,
            showSymbol: false,
            connectNulls: true,
            data: samples.map((s) => [s.ts, s.memory_psi_some_avg10 ?? 0]),
            lineStyle: { width: 2, color: "#a78bfa" },
            itemStyle: { color: "#a78bfa" },
          },
          {
            name: "I/O PSI",
            type: "line",
            smooth: 0.25,
            showSymbol: false,
            data: samples.map((s) => [s.ts, s.io_psi_some_avg10]),
            lineStyle: { width: 2, color: "#fbbf24" },
            itemStyle: { color: "#fbbf24" },
          },
        ],
      },
      true,
    );

    availabilityChart.setOption(
      {
        ...chartBase(),
        legend: {
          ...chartBase().legend,
          textStyle: { color: "#8fa1bd", fontSize: 11 },
        },
        grid: { left: 54, right: 44, top: 34, bottom: 26 },
        xAxis: {
          type: "time",
          boundaryGap: false,
          axisLine,
          axisTick: { show: false },
          axisLabel: { ...axisLabel, hideOverlap: true },
          splitLine: { show: false },
        },
        yAxis: [
          {
            type: "value",
            name: "GiB",
            nameTextStyle: { color: "#6e819f", fontSize: 10 },
            axisLabel: {
              ...axisLabel,
              formatter: (v: number) => v.toFixed(1),
            },
            splitLine,
          },
          {
            type: "value",
            name: "数量",
            min: 0,
            minInterval: 1,
            nameTextStyle: { color: "#6e819f", fontSize: 10 },
            axisLabel,
            splitLine: { show: false },
          },
        ],
        series: [
          {
            name: "可用内存 (GiB)",
            type: "line",
            yAxisIndex: 0,
            smooth: 0.25,
            showSymbol: false,
            data: samples.map((s) => [s.ts, Number((s.mem_available_kb / 1024 / 1024).toFixed(3))]),
            lineStyle: { width: 2, color: "#34d399" },
            itemStyle: { color: "#34d399" },
            areaStyle: { color: "rgba(52, 211, 153, 0.10)" },
          },
          {
            name: "Offender 数",
            type: "line",
            yAxisIndex: 1,
            step: "end",
            showSymbol: false,
            data: samples.map((s) => [s.ts, s.offenders]),
            lineStyle: { width: 1.7, color: "#fbbf24" },
            itemStyle: { color: "#fbbf24" },
          },
          {
            name: "已施加限制",
            type: "line",
            yAxisIndex: 1,
            step: "end",
            showSymbol: false,
            data: samples.map((s) => [s.ts, s.applied_limits]),
            lineStyle: { width: 1.7, color: "#a78bfa", type: "dashed" },
            itemStyle: { color: "#a78bfa" },
          },
        ],
      },
      true,
    );
  }

  function handleResize() {
    pressureChart?.resize();
    availabilityChart?.resize();
  }

  onMount(() => {
    pressureChart = echarts.init(pressureEl);
    availabilityChart = echarts.init(availabilityEl);
    mounted = true;
    window.addEventListener("resize", handleResize);
    renderCharts(samplesInRange);
  });

  onDestroy(() => {
    mounted = false;
    window.removeEventListener("resize", handleResize);
    pressureChart?.dispose();
    availabilityChart?.dispose();
    pressureChart = null;
    availabilityChart = null;
  });

  $: if (mounted) {
    renderCharts(samplesInRange);
  }
</script>

{#if history.length === 0}
  <div class="empty-state">
    <div class="empty-icon">
      <svg viewBox="0 0 24 24" fill="none" stroke="currentColor" stroke-width="1.6">
        <path d="M4 19V5M4 19h16" />
        <path d="m7 15 3-4 3 2 4-6 3 3" />
      </svg>
    </div>
    <h2>暂无历史数据</h2>
    <p>
      守护进程会每 10 秒记录一次压力采样，并在启动、进入保活、退出保活、限制对象变化时写入事件。
      请确认服务已运行且历史目录可写。
    </p>
    <p style="margin-top: 14px; font-size: 11.5px; color: #6e819f">IPC Socket：{socketPath}</p>
  </div>
{:else}
  <div class="stack">
    <section class="card">
      <div class="card-head" style="margin-bottom: 10px">
        <div>
          <div class="card-title">观察区间</div>
          <div class="card-sub">
            以最新一条记录时间 {latestTs ? formatDateTime(latestTs) : "—"} 为终点；曲线数据来自历史采样
          </div>
        </div>
        <div class="range-row">
          {#each ranges as range}
            <button
              class:active={rangeMs === range.ms}
              class="range-btn"
              on:click={() => (rangeMs = range.ms)}
            >
              {range.label}
            </button>
          {/each}
        </div>
      </div>
      <div class="mini-stats">
        <div class="mini-stat">
          <div class="label">进入保活次数</div>
          <div class="value">{engagedCount}</div>
        </div>
        <div class="mini-stat">
          <div class="label">退出并还原次数</div>
          <div class="value">{releasedCount}</div>
        </div>
        <div class="mini-stat">
          <div class="label">采样点数量</div>
          <div class="value">{samplesInRange.length}</div>
        </div>
      </div>
    </section>

    <section class="card">
      <div class="card-head">
        <div>
          <div class="card-title">压力曲线（PSI some avg10）</div>
          <div class="card-sub">CPU、内存、I/O 的停顿时间比例；越高说明任务等待资源越明显</div>
        </div>
        {#if active}
          <span class="chip amber">当前保活中</span>
        {:else if status}
          <span class="chip green">当前空闲</span>
        {/if}
      </div>
      {#if samplesInRange.length === 0}
        <div class="empty-inline">当前时间范围没有采样点</div>
      {:else}
        <div class="chart" bind:this={pressureEl}></div>
      {/if}
    </section>

    <section class="card">
      <div class="card-head">
        <div>
          <div class="card-title">可用内存与限制数量</div>
          <div class="card-sub">左轴为 MemAvailable（GiB），右轴为 offender 数量与已施加限制数量</div>
        </div>
      </div>
      {#if samplesInRange.length === 0}
        <div class="empty-inline">当前时间范围没有采样点</div>
      {:else}
        <div class="chart small" bind:this={availabilityEl}></div>
      {/if}
    </section>

    {#if allEvents.length > 0 && eventsInRange.length === 0}
      <div class="callout">
        <span>当前时间范围内没有事件。可以切换到更大的时间范围查看更早的保活记录。</span>
      </div>
    {/if}

    <section class="card">
      <div class="card-head">
        <div>
          <div class="card-title">事件时间线</div>
          <div class="card-sub">
            当前区间共 {eventsInRange.length} 条事件，按时间倒序显示最近 {timelineEvents.length} 条
          </div>
        </div>
        <div class="chips" style="margin-top: 0">
          {#if lastEngaged}
            <span class="chip amber">最近触发 {formatDateTime(lastEngaged.ts)}</span>
          {/if}
          {#if lastReleased}
            <span class="chip green">最近还原 {formatDateTime(lastReleased.ts)}</span>
          {/if}
        </div>
      </div>
      {#if timelineEvents.length === 0}
        <div class="empty-inline">当前时间范围内暂无事件</div>
      {:else}
        <div class="timeline">
          {#each timelineEvents as event}
            <div class="event-row">
              <span class={`event-dot ${eventTone(event.event)}`}></span>
              <div class="event-body">
                <div class="event-top">
                  <span class="event-title">{eventLabel(event.event)}</span>
                  <span class="event-time">
                    {formatDateTime(event.ts)} · {formatClock(event.ts)}（{formatRelative(event.ts, now)}）
                  </span>
                </div>
                {#if event.reasons?.length}
                  <div class="event-detail">
                    触发原因：
                    {#each event.reasons as reason}
                      <span class="chip amber mono">{reason}</span>
                    {/each}
                  </div>
                {/if}
                {#if event.offenders?.length}
                  <div class="event-detail">
                    限制对象：
                    {#each event.offenders as cg}
                      <span class="chip mono">{shortText(cg)}</span>
                    {/each}
                  </div>
                {/if}
                {#if event.message}
                  <div class="event-detail">{event.message}</div>
                {/if}
                {#if event.event === "engaged" && event.reasons?.length}
                  <div class="event-detail" style="color: #6e819f">
                    保活会持续到压力连续恢复，期间按当前规则保护关键服务并限制重负载任务。
                  </div>
                {/if}
              </div>
            </div>
          {/each}
        </div>
      {/if}
    </section>
  </div>
{/if}

<script context="module" lang="ts">
  function shortText(path: string): string {
    const parts = path.split("/").filter(Boolean);
    if (parts.length <= 2) return path;
    return "…/" + parts.slice(-2).join("/");
  }
</script>
