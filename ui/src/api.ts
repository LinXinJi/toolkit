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

export const api = {
  envInfo: () => invoke<EnvInfo>("env_info"),
  search: (q: string, limit = 200, offset = 0) =>
    invoke<ToolSummary[]>("search", { q, limit, offset }),
  pending: (limit = 200) => invoke<ToolSummary[]>("pending", { limit }),
  detail: (id: number) => invoke<Tool | null>("tool_detail", { id }),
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
