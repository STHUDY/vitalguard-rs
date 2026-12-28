<script lang="ts">
  import {
    formatBytes,
    formatCpuQuota,
    formatIoLimit,
    formatLimitValue,
    shortCgroup,
  } from "./format";
  import type { RuntimeStatus } from "./types";

  export let status: RuntimeStatus | null;
  export let online: boolean;

  $: active = status?.survival.state === "active";
  $: applied = status?.applied_limits ?? [];
  $: offenders = status?.offenders ?? [];
  $: protectedLimits = status?.protected_limits ?? [];
  $: protections = status?.protection ?? [];
  $: protectedCgroups = status?.protected_cgroups ?? [];

  function kindOf(cgroup: string): { label: string; tone: string } {
    if (!status) return { label: "限制", tone: "slate" };
    if (status.offenders.some((o) => o.cgroup === cgroup)) {
      return { label: "重负载限制", tone: "amber" };
    }
    if (status.protected_limits.some((p) => p.cgroup === cgroup)) {
      return { label: "保护性上限", tone: "violet" };
    }
    if (status.protection.some((p) => p.cgroup === cgroup)) {
      return { label: "关键服务保护", tone: "cyan" };
    }
    return { label: "cgroup", tone: "slate" };
  }

  function fileTone(file: string): string {
    if (file === "cpu.max") return "cyan";
    if (file === "memory.high" || file === "memory.max") return "amber";
    if (file === "memory.low" || file === "cpu.weight") return "green";
    if (file === "io.max") return "violet";
    return "slate";
  }
</script>

{#if !status}
  <div class="empty-state">
    <div class="empty-icon">
      <svg viewBox="0 0 24 24" fill="none" stroke="currentColor" stroke-width="1.6">
        <path d="M4 7h10M18 7h2M4 17h2M10 17h10" />
        <circle cx="16" cy="7" r="2" />
        <circle cx="8" cy="17" r="2" />
      </svg>
    </div>
    <h2>暂无实时状态</h2>
    <p>启动 vitalguard-rs 服务后，这里会显示当前实际写入 cgroup 的全部限制。</p>
  </div>
{:else}
  <div class="stack">
    {#if !online}
      <div class="banner banner-warn" style="margin: 0">
        守护进程状态文件已过期，下面显示的是最后一次快照中的限制。
      </div>
    {/if}

    {#if active && applied.length === 0}
      <div class="callout amber">
        <span>
          保活状态已激活，但执行器当前没有记录到成功施加的限制。可能是 cgroup 写入失败或目标 cgroup 不存在，请检查
          <code class="mono">journalctl -u vitalguard-rs</code>。
        </span>
      </div>
    {:else if !active}
      <div class="callout green">
        <span>
          当前处于 <strong>Idle（空闲）</strong> 状态，没有对任何 cgroup 施加临时限制。下面仍会展示受保护 cgroup 名单和最近一次快照中的信息。
        </span>
      </div>
    {/if}

    <section class="card">
      <div class="card-head">
        <div>
          <div class="card-title section-title-row">
            已施加的限制
            <span class="count-pill">{applied.length}</span>
          </div>
          <div class="card-sub">来自执行器 journal 的真实写入结果：当前值 → 原始值（释放时还原）</div>
        </div>
      </div>
      {#if applied.length === 0}
        <div class="empty-inline">当前没有已施加的 cgroup 文件修改</div>
      {:else}
        <div class="table-wrap">
          <table class="data">
            <thead>
              <tr>
                <th>类型</th>
                <th>资源组（cgroup）</th>
                <th>控制文件</th>
                <th>当前值</th>
                <th>原始值</th>
              </tr>
            </thead>
            <tbody>
              {#each applied as limit}
                <tr>
                  <td>
                    <span class={`badge ${kindOf(limit.cgroup).tone}`}>{kindOf(limit.cgroup).label}</span>
                  </td>
                  <td class="cgroup-cell" title={limit.cgroup}>{limit.cgroup}</td>
                  <td><span class={`badge ${fileTone(limit.file)}`}>{limit.file}</span></td>
                  <td class="value-cell" title={limit.current}>{formatLimitValue(limit.file, limit.current)}</td>
                  <td class="value-cell muted" title={limit.original}>{formatLimitValue(limit.file, limit.original)}</td>
                </tr>
              {/each}
            </tbody>
          </table>
        </div>
      {/if}
    </section>

    <section class="card">
      <div class="card-head">
        <div>
          <div class="card-title section-title-row">
            重负载限制对象
            <span class="count-pill">{offenders.length}</span>
          </div>
          <div class="card-sub">被保活模式识别为 offender 的 cgroup 及其目标上限</div>
        </div>
      </div>
      {#if offenders.length === 0}
        <div class="empty-inline">当前没有 offender（未进入保活或没有满足阈值的 cgroup）</div>
      {:else}
        <div class="table-wrap">
          <table class="data">
            <thead>
              <tr>
                <th>资源组（cgroup）</th>
                <th>CPU 配额</th>
                <th>memory.high</th>
                <th>memory.max</th>
                <th>I/O 限制</th>
              </tr>
            </thead>
            <tbody>
              {#each offenders as off}
                <tr>
                  <td class="cgroup-cell" title={off.cgroup}>{off.cgroup}</td>
                  <td class="value-cell">
                    {formatCpuQuota(off.cpu_quota_usec, off.cpu_period_usec)}
                    <span class="muted">（{off.cpu_quota_usec}/{off.cpu_period_usec}）</span>
                  </td>
                  <td class="value-cell">{formatBytes(off.memory_high_bytes)}</td>
                  <td class="value-cell muted">
                    {off.memory_max_bytes ? formatBytes(off.memory_max_bytes) : "未启用"}
                  </td>
                  <td class="value-cell muted">{formatIoLimit(off.io)}</td>
                </tr>
              {/each}
            </tbody>
          </table>
        </div>
      {/if}
    </section>

    {#if protectedLimits.length > 0}
      <section class="card">
        <div class="card-head">
          <div>
            <div class="card-title section-title-row">
              受保护 cgroup 的保护性上限
              <span class="count-pill">{protectedLimits.length}</span>
            </div>
            <div class="card-sub">受保护对象自身出现超高 CPU/内存/I/O 占用时，仅对触发维度施加硬上限</div>
          </div>
        </div>
        <div class="table-wrap">
          <table class="data">
            <thead>
              <tr>
                <th>资源组（cgroup）</th>
                <th>cpu.max</th>
                <th>memory.high</th>
                <th>memory.max</th>
                <th>I/O 限制</th>
              </tr>
            </thead>
            <tbody>
              {#each protectedLimits as p}
                <tr>
                  <td class="cgroup-cell" title={p.cgroup}>{p.cgroup}</td>
                  <td class="value-cell muted">
                    {p.cpu_max
                      ? `${formatCpuQuota(p.cpu_max.quota_usec, p.cpu_max.period_usec)}（${p.cpu_max.quota_usec}/${p.cpu_max.period_usec}）`
                      : "未触发"}
                  </td>
                  <td class="value-cell muted">{p.memory_high_bytes ? formatBytes(p.memory_high_bytes) : "未触发"}</td>
                  <td class="value-cell muted">{p.memory_max_bytes ? formatBytes(p.memory_max_bytes) : "未启用"}</td>
                  <td class="value-cell muted">{formatIoLimit(p.io)}</td>
                </tr>
              {/each}
            </tbody>
          </table>
        </div>
      </section>
    {/if}

    <section class="card">
      <div class="card-head">
        <div>
          <div class="card-title section-title-row">
            受保护目标（cpu.weight / memory.low）
            <span class="count-pill">{protections.length}</span>
          </div>
          <div class="card-sub">保活期间会提高关键 cgroup 的调度权重和内存保护值</div>
        </div>
      </div>
      {#if protections.length === 0}
        <div class="empty-inline">当前没有正在生效的保护配置（Idle 时保护值不写入，或配置为空）</div>
      {:else}
        <div class="table-wrap">
          <table class="data">
            <thead>
              <tr>
                <th>资源组（cgroup）</th>
                <th>cpu.weight</th>
                <th>memory.low</th>
              </tr>
            </thead>
            <tbody>
              {#each protections as p}
                <tr>
                  <td class="cgroup-cell" title={p.cgroup}>{p.cgroup}</td>
                  <td class="value-cell">{p.cpu_weight}</td>
                  <td class="value-cell">{formatBytes(p.memory_low_bytes)}</td>
                </tr>
              {/each}
            </tbody>
          </table>
        </div>
      {/if}
    </section>

    <section class="card">
      <div class="card-head">
        <div>
          <div class="card-title section-title-row">
            受保护 Cgroup 名单
            <span class="count-pill">{protectedCgroups.length}</span>
          </div>
          <div class="card-sub">来自分类器：关键进程所在 cgroup、其祖先闭包及显式保护名单，不会被选作 offender</div>
        </div>
      </div>
      {#if protectedCgroups.length === 0}
        <div class="empty-inline">当前没有受保护 cgroup（请检查配置文件中的保护名单）</div>
      {:else}
        <div class="list-paths">
          {#each protectedCgroups as cg}
            <div class="list-path" title={cg}>{cg}</div>
          {/each}
        </div>
      {/if}
    </section>
  </div>
{/if}
