<script lang="ts">
  import { saveProtectedProcesses } from "./api";
  import { shortCgroup } from "./format";
  import type { ProcessInfoStatus, RuntimeStatus } from "./types";

  export let status: RuntimeStatus | null;
  export let processes: ProcessInfoStatus[];
  export let onSaved: () => Promise<void> | void;

  let selected: Set<string> = new Set();
  let dirty = false;
  let syncedKey = "";
  let search = "";
  let showSkipped = false;
  let customPattern = "";
  let saving = false;
  let saveMessage = "";
  let saveError = "";

  interface ProcessGroup {
    comm: string;
    count: number;
    exe: string | null;
    cgroups: string[];
    kind: string;
  }

  const kindOrder: Record<string, number> = {
    critical: 4,
    isolate_pid: 3,
    throttle_group: 2,
    skip: 1,
  };

  $: managedKey = status ? [...status.managed_processes].sort().join("\u0000") : "";
  $: if (status && !dirty && managedKey !== syncedKey) {
    selected = new Set(status.managed_processes);
    syncedKey = managedKey;
  }

  $: basePatterns = status
    ? status.configured_processes.filter((p) => !status!.managed_processes.includes(p))
    : [];
  $: selectedList = [...selected].sort();
  $: groups = buildGroups(processes, search, showSkipped);

  function buildGroups(
    list: ProcessInfoStatus[],
    query: string,
    includeSkipped: boolean,
  ): ProcessGroup[] {
    const map = new Map<
      string,
      { count: number; exe: string | null; cgroups: Set<string>; kind: string }
    >();
    const q = query.trim().toLowerCase();
    for (const proc of list) {
      if (!includeSkipped && proc.kind === "skip") continue;
      if (
        q &&
        !proc.comm.toLowerCase().includes(q) &&
        !(proc.exe ?? "").toLowerCase().includes(q) &&
        !proc.cgroup.toLowerCase().includes(q)
      ) {
        continue;
      }
      let entry = map.get(proc.comm);
      if (!entry) {
        entry = { count: 0, exe: proc.exe, cgroups: new Set(), kind: proc.kind };
        map.set(proc.comm, entry);
      }
      entry.count += 1;
      if (!entry.exe && proc.exe) entry.exe = proc.exe;
      entry.cgroups.add(proc.cgroup);
      if ((kindOrder[proc.kind] ?? 0) > (kindOrder[entry.kind] ?? 0)) {
        entry.kind = proc.kind;
      }
    }
    return [...map.entries()]
      .map(([comm, entry]) => ({
        comm,
        count: entry.count,
        exe: entry.exe,
        cgroups: [...entry.cgroups].sort(),
        kind: entry.kind,
      }))
      .sort((a, b) => {
        const ak = kindOrder[a.kind] ?? 0;
        const bk = kindOrder[b.kind] ?? 0;
        if (ak !== bk) return bk - ak;
        return a.comm.localeCompare(b.comm);
      });
  }

  function kindLabel(kind: string): string {
    switch (kind) {
      case "critical":
        return "关键进程";
      case "isolate_pid":
        return "同组隔离";
      case "throttle_group":
        return "可限流";
      case "skip":
        return "跳过";
      default:
        return kind;
    }
  }

  function kindTone(kind: string): string {
    switch (kind) {
      case "critical":
        return "cyan";
      case "isolate_pid":
        return "violet";
      case "throttle_group":
        return "amber";
      default:
        return "slate";
    }
  }

  function toggle(comm: string) {
    const next = new Set(selected);
    if (next.has(comm)) next.delete(comm);
    else next.add(comm);
    selected = next;
    dirty = true;
    saveMessage = "";
    saveError = "";
  }

  function removePattern(pattern: string) {
    const next = new Set(selected);
    next.delete(pattern);
    selected = next;
    dirty = true;
    saveMessage = "";
    saveError = "";
  }

  function addCustomPattern() {
    const value = customPattern.trim();
    if (!value) return;
    if ([...value].length > 200 || /[\u0000-\u001f]/.test(value)) {
      saveError = "匹配规则不能超过 200 个字符，且不能包含控制字符";
      return;
    }
    const next = new Set(selected);
    next.add(value);
    selected = next;
    customPattern = "";
    dirty = true;
    saveMessage = "";
    saveError = "";
  }

  function resetSelection() {
    if (!status) return;
    selected = new Set(status.managed_processes);
    dirty = false;
    saveMessage = "";
    saveError = "";
  }

  async function save() {
    saving = true;
    saveError = "";
    saveMessage = "";
    const result = await saveProtectedProcesses(selectedList);
    if (result.ok) {
      saveMessage = result.message ?? "已保存并热加载";
      dirty = false;
      syncedKey = managedKey;
      window.setTimeout(() => {
        onSaved();
      }, 1200);
    } else {
      saveError = result.error ?? "保存失败";
    }
    saving = false;
  }

  function exeBasename(path: string | null): string {
    if (!path) return "—";
    const parts = path.split("/");
    return parts[parts.length - 1] || path;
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
    <h2>暂无守护进程状态</h2>
    <p>启动 vitalguard-rs 服务后，这里会显示运行中的进程列表并允许选择需要保护的进程。</p>
  </div>
{:else}
  <div class="stack">
    <section class="hero-card">
      <div class="hero-main">
        <div class="hero-icon">
          <svg viewBox="0 0 24 24" fill="none" stroke="currentColor" stroke-width="1.8">
            <path d="M12 3 4.5 6v5.5c0 4.4 3 8.2 7.5 9.5 4.5-1.3 7.5-5.1 7.5-9.5V6L12 3Z" />
            <path d="m8.5 12 2.3 2.3 4.7-4.8" />
          </svg>
        </div>
        <div>
          <div class="hero-kicker">PROTECTED PROCESSES</div>
          <div class="hero-title">选择需要保活的进程</div>
          <div class="hero-desc">
            勾选运行中的进程或添加自定义匹配规则；点击保存后由 root 权限的 vitalguard-rs 校验并写入
            <span class="mono">{status.daemon.gui_config_path}</span>，随后热加载合并配置。GUI 本身不直接写系统配置。
          </div>
        </div>
      </div>
      <div class="hero-meta">
        <div><strong>GUI 已选 {selectedList.length} 条</strong></div>
        <div>基础配置 {basePatterns.length} 条（只读）</div>
        <div>当前生效合并后 {status.configured_processes.length} 条</div>
      </div>
    </section>

    <div class="callout">
      <span>
        基础配置中的保护规则来自 <span class="mono">10-system.toml</span>、<span class="mono">20-desktop.toml</span> 等其他文件，
        在这里只能查看、不能移除（数组配置按加载顺序追加）；本页面管理的是独立的 GUI 配置文件。
        保存后守护进程会立即重新加载配置，下一采样周期生效。
      </span>
    </div>

    {#if saveError}
      <div class="banner banner-error" style="margin: 0">{saveError}</div>
    {/if}
    {#if saveMessage}
      <div class="banner banner-ok" style="margin: 0">{saveMessage}</div>
    {/if}

    <section class="card">
      <div class="card-head">
        <div>
          <div class="card-title section-title-row">
            GUI 管理的保活规则
            <span class="count-pill">{selectedList.length}</span>
            {#if dirty}
              <span class="badge amber">未保存</span>
            {/if}
          </div>
          <div class="card-sub">保存后写入 {status.daemon.gui_config_path} 的 [protection].critical_processes</div>
        </div>
        <div class="toolbar">
          <button class="btn ghost" on:click={resetSelection} disabled={saving || !dirty}>撤销修改</button>
          <button class="btn primary" on:click={save} disabled={saving || !dirty}>
            {saving ? "保存中…" : "保存并应用"}
          </button>
        </div>
      </div>

      <div class="custom-row">
        <input
          class="text-input"
          bind:value={customPattern}
          placeholder="添加自定义匹配规则（支持 * 和 ?，例如 kwin_* 或 /usr/bin/my-app）"
          on:keydown={(e) => {
            if (e.key === "Enter") addCustomPattern();
          }}
        />
        <button class="btn" on:click={addCustomPattern} disabled={saving}>添加规则</button>
      </div>

      {#if selectedList.length === 0}
        <div class="empty-inline">GUI 还没有选择任何保活进程；可以在下方列表中勾选，或输入自定义规则。</div>
      {:else}
        <div class="chips" style="margin-top: 12px">
          {#each selectedList as pattern (pattern)}
            <span class="chip cyan mono">
              {pattern}
              <button
                class="chip-remove"
                title="移除规则"
                on:click={() => removePattern(pattern)}
                disabled={saving}>×</button>
            </span>
          {/each}
        </div>
      {/if}
    </section>

    <section class="card">
      <div class="card-head">
        <div>
          <div class="card-title section-title-row">
            运行中的进程
            <span class="count-pill">{groups.length}</span>
          </div>
          <div class="card-sub">按进程名（comm）聚合显示；勾选后会以该进程名作为保护规则</div>
        </div>
        <div class="toolbar">
          <label class="check-label">
            <input type="checkbox" bind:checked={showSkipped} />
            显示跳过项
          </label>
          <input
            class="text-input search-input"
            bind:value={search}
            placeholder="搜索进程名 / 可执行文件 / cgroup"
          />
        </div>
      </div>

      {#if processes.length === 0}
        <div class="empty-inline">
          守护进程尚未返回进程列表；请确认 vitalguard-rs 已更新到支持 IPC processes 命令的版本并正在运行。
        </div>
      {:else if groups.length === 0}
        <div class="empty-inline">没有匹配当前搜索条件的进程</div>
      {:else}
        <div class="table-wrap process-table-wrap">
          <table class="data">
            <thead>
              <tr>
                <th style="width: 42px"></th>
                <th>进程名（comm）</th>
                <th>可执行文件</th>
                <th>分类</th>
                <th>进程数</th>
                <th>所在 cgroup</th>
              </tr>
            </thead>
            <tbody>
              {#each groups as group (group.comm)}
                <tr
                  class:selected-row={selected.has(group.comm)}
                  class="clickable-row"
                  on:click={() => toggle(group.comm)}
                >
                  <td>
                    <input
                      type="checkbox"
                      checked={selected.has(group.comm)}
                      aria-label={`选择 ${group.comm}`}
                      on:click|stopPropagation={() => toggle(group.comm)}
                    />
                  </td>
                  <td class="value-cell" title={group.comm}>{group.comm}</td>
                  <td class="cgroup-cell" title={group.exe ?? ""}>{exeBasename(group.exe)}</td>
                  <td><span class={`badge ${kindTone(group.kind)}`}>{kindLabel(group.kind)}</span></td>
                  <td class="value-cell muted">{group.count}</td>
                  <td class="cgroup-cell" title={group.cgroups.join("\n")}>
                    {shortCgroup(group.cgroups[0] ?? "")}
                    {#if group.cgroups.length > 1}
                      <span class="muted"> 等 {group.cgroups.length} 个</span>
                    {/if}
                  </td>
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
            基础配置中的规则（只读）
            <span class="count-pill">{basePatterns.length}</span>
          </div>
          <div class="card-sub">
            来自系统基础配置文件和其它手工配置；如需修改请编辑对应 TOML 文件，GUI 保存不会删除它们
          </div>
        </div>
      </div>
      {#if basePatterns.length === 0}
        <div class="empty-inline">没有额外的只读基础规则</div>
      {:else}
        <div class="chips" style="margin-top: 4px; max-height: 180px; overflow-y: auto">
          {#each basePatterns as pattern (pattern)}
            <span class="chip mono">{pattern}</span>
          {/each}
        </div>
      {/if}
    </section>
  </div>
{/if}
