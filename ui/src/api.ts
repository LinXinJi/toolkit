/** IPC 封装：前端只认这一层，换后端实现不用改组件。 */
import { invoke } from "@tauri-apps/api/core";

export type Kind = "exe" | "cli" | "script" | "shortcut" | "msix" | "url" | "plugin";

export interface ToolSummary {
  id: number;
  name: string;
  kind: Kind;
  version: string | null;
  path: string | null;
  desc_short: string | null;
  icon_key: string | null;
  favorite: boolean;
  use_score: number;
  status: "ok" | "missing" | "moved" | "locked";
  last_launched: number | null;
}

export interface Counts {
  confirmed: number;
  /** 星标数 */
  favorites: number;
  pending: number;
  /** 已丢弃（墓碑）计数 */
  rejected: number;
  launches: number;
}

export interface EnvInfo {
  data_dir: string;
  mode: string;
  reason: string;
  journal: string;
  media: string;
  db_uuid: string;
  schema_version: string;
  db_bytes: number;
  writable: boolean;
  warnings: string[];
  counts: Counts;
  /** 已缓存的图标文件数 */
  icons: number;
}

export interface LaunchSpec {
  exe: string;
  args: string[];
  cwd: string | null;
  shell: string;
  elevate: boolean;
}

export interface Tool {
  id: number | null;
  uid: string;
  name: string;
  kind: Kind;
  path: string | null;
  version: string | null;
  version_src: string | null;
  arch: string | null;
  subsystem: string | null;
  vendor: string | null;
  desc_short: string | null;
  desc_long: string | null;
  desc_src: string | null;
  status: string;
  size_bytes: number | null;
  head_hash: string | null;
  favorite: boolean;
  use_score: number;
  launch_spec: LaunchSpec;
  review_state: string;
  source: string | null;
  launch_count: number;
  last_launched: number | null;
}

export interface LaunchReport {
  command_line: string;
  cwd: string | null;
  pid: number | null;
  exit_code: number | null;
  duration_ms: number | null;
  executed: boolean;
}

export interface DiscoverReport {
  registry: string | null;
  start_menu: string | null;
  apps: string | null;
  path_env: string | null;
  added: number;
  pending_total: number;
}

export interface Progress {
  stage: string;
  label: string;
  done: number;
  total: number;
  finished: boolean;
  message: string;
  /** 本阶段新增的草稿数（>0 时界面自动切到"待确认"） */
  added: number;
}

export const PROGRESS_EVENT = "tk://progress";

export interface DocSummary {
  id: number;
  title: string;
  kind: string;
  has_text: boolean;
  bytes: number;
}

export interface DocText {
  text: string;
  total_lines: number;
  truncated: boolean;
  has_text: boolean;
}

export interface AiState {
  configured: boolean;
  model: string;
  base_url: string;
  tokens_today: number;
  daily_budget: number;
  cache_entries: number;
}

export interface DescribeReply {
  /** 一句话（写入 desc_short） */
  desc: string;
  /** 完整说明（写入 desc_long），模型没给则为 null */
  desc_long: string | null;
  /** 模型自述的依据（README / --help / 仅文件名…） */
  basis: string | null;
  tags: string[];
  category: string | null;
  degraded: boolean;
}

export interface AskCitation {
  doc_id: number;
  tool_name: string;
  title: string;
  kind: string;
}

export interface AskReply {
  text: string;
  citations: AskCitation[];
  cached: boolean;
}

// ── 手动导入（GUI 版「受控导入」，设计见 docs/04）──

/** 后端探到的草稿：都是「值从哪来」可追溯的，用户可改 */
export interface ImportPreview {
  path: string;
  exists: boolean;
  is_dir: boolean;
  name: string;
  kind: Kind;
  version: string | null;
  arch: string | null;
  subsystem: string | null;
  vendor: string | null;
  desc_short: string | null;
  size_bytes: number | null;
  head_hash: string | null;
  signed: boolean;
  shell: string;
  cwd: string | null;
  command_line: string;
  existing_id: number | null;
  existing_name: string | null;
  warnings: string[];
}

export interface ImportDraft {
  path: string;
  name: string;
  kind: string;
  args: string[];
  cwd: string | null;
  shell: string;
  elevate: boolean;
  desc_short: string | null;
  desc_long: string | null;
  version: string | null;
}

/** 扫描噪音忽略规则（存 settings.scan.ignore，可编辑） */
export interface IgnoreRules {
  dirs: string[];
  names: string[];
  paths: string[];
}

export interface IgnorePayload {
  rules: IgnoreRules;
  defaults: IgnoreRules;
  /** 待确认里被现有规则命中的条数 */
  matched: number;
  pending: number;
}

// ── 配置文件管理（docs/04 §5）──

/** 已登记的配置：一个工具可挂多个（文件或整个目录） */
export interface ConfigRow {
  id: number;
  path: string;
  kind: string;
  fmt: string | null;
  label: string | null;
  sensitive: boolean;
  exists: boolean;
  size_bytes: number | null;
  mtime: number | null;
  sha256: string | null;
  snapshots: number;
  added_at: number;
  name: string;
}

export interface ConfigCandidate {
  path: string;
  kind: string;
  reason: string;
  sensitive: boolean;
  exists: boolean;
  registered: boolean;
}

export interface SnapshotRow {
  id: number;
  taken_at: number;
  reason: string;
  bytes: number | null;
  note: string | null;
}

export interface ConfigPreview {
  path: string;
  masked: string;
  raw: string | null;
  sensitive: boolean;
  is_dir: boolean;
}

/** 左栏「按类型」的计数（后端 GROUP BY，不受列表分页影响） */
export interface KindCount {
  kind: Kind;
  n: number;
}

export const api = {
  envInfo: () => invoke<EnvInfo>("env_info"),
  search: (q: string, limit = 200, offset = 0) =>
    invoke<ToolSummary[]>("search", { q, limit, offset }),
  pending: (limit = 200) => invoke<ToolSummary[]>("pending", { limit }),
  kindCounts: (q: string) => invoke<KindCount[]>("kind_counts", { q }),
  detail: (id: number) => invoke<Tool | null>("tool_detail", { id }),
  setFavorite: (id: number, on: boolean) => invoke<void>("set_favorite", { id, on }),
  review: (ids: number[], action: "accept" | "reject" | "pending") =>
    invoke<number>("review", { ids, action }),
  launch: (id: number, dryRun: boolean) =>
    invoke<LaunchReport>("launch_tool", { id, dryRun }),
  discover: (
    registry: boolean,
    startMenu: boolean,
    apps: boolean,
    pathEnv: boolean,
    dryRun: boolean,
  ) =>
    invoke<DiscoverReport>("discover", { registry, startMenu, apps, pathEnv, dryRun }),

  /** 后台启动发现，立刻返回；进度走 PROGRESS_EVENT 事件 */
  startDiscover: (registry: boolean, startMenu: boolean, apps: boolean, pathEnv: boolean) =>
    invoke<void>("start_discover", { registry, startMenu, apps, pathEnv }),

  /** 后台启动目录扫描，进度同样走事件 */
  startScan: (path: string, force = false) => invoke<void>("start_scan", { path, force }),

  /** 取消正在进行的目录扫描（置位取消令牌，遍历会尽快退出） */
  cancelScan: () => invoke<boolean>("cancel_scan"),

  // ── 配置文件 ──
  toolConfigs: (toolId: number) => invoke<ConfigRow[]>("tool_configs", { toolId }),
  configCandidates: (toolId: number) =>
    invoke<ConfigCandidate[]>("config_candidates", { toolId }),
  configRegister: (toolId: number, path: string, label: string | null) =>
    invoke<ConfigRow>("config_register", { toolId, path, label }),
  configPreview: (configId: number, raw: boolean) =>
    invoke<ConfigPreview>("config_preview", { configId, raw }),
  configSnapshot: (configId: number, note: string | null) =>
    invoke<SnapshotRow[]>("config_snapshot", { configId, note }),
  configSnapshots: (configId: number) =>
    invoke<SnapshotRow[]>("config_snapshots", { configId }),
  configDiff: (configId: number) => invoke<string>("config_diff", { configId }),
  configRestore: (configId: number, snapshotId: number) =>
    invoke<string>("config_restore", { configId, snapshotId }),
  configOpen: (configId: number) => invoke<void>("config_open", { configId }),

  // ── 文档（M3b）──
  toolDocs: (toolId: number) => invoke<DocSummary[]>("tool_docs", { toolId }),
  docText: (docId: number) => invoke<DocText>("doc_text", { docId }),
  docOpen: (docId: number) => invoke<void>("doc_open", { docId }),
  docIndexTool: (toolId: number) => invoke<string>("doc_index_tool", { toolId }),
  docAdd: (toolId: number, path: string, title: string | null) =>
    invoke<string>("doc_add", { toolId, path, title }),

  // ── AI（M4b）──
  aiState: () => invoke<AiState>("ai_state"),
  aiDescribe: (toolId: number, refresh = false) =>
    invoke<DescribeReply>("ai_describe", { toolId, refresh }),
  aiApplyDescription: (toolId: number, desc: string, descLong: string | null, tags: string[]) =>
    invoke<void>("ai_apply_description", { toolId, desc, descLong, tags }),
  aiAsk: (question: string, topK: number) =>
    invoke<AskReply>("ai_ask", { question, topK }),

  // ── 手动导入 / 噪音规则 ──
  probeImport: (path: string) => invoke<ImportPreview>("probe_import", { path }),
  importTool: (draft: ImportDraft) => invoke<ToolSummary>("import_tool", { draft }),
  ignoreRules: () => invoke<IgnorePayload>("ignore_rules"),
  setIgnoreRules: (dirs: string[], names: string[], paths: string[]) =>
    invoke<IgnorePayload>("set_ignore_rules", { dirs, names, paths }),
  purgePendingNoise: () => invoke<IgnorePayload>("purge_pending_noise"),

  /** 取图标（BMP 字节）；空数组表示没有图标 */
  iconFor: (id: number) => invoke<ArrayBuffer | Uint8Array>("icon_for", { id }),
};

export function humanBytes(n: number): string {
  if (n < 1024) return `${n} B`;
  const units = ["KB", "MB", "GB"];
  let v = n / 1024;
  let i = 0;
  while (v >= 1024 && i < units.length - 1) {
    v /= 1024;
    i++;
  }
  return `${v.toFixed(1)} ${units[i]}`;
}
