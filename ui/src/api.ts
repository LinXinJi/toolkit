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

export const api = {
  envInfo: () => invoke<EnvInfo>("env_info"),
  search: (q: string, limit = 200, offset = 0) =>
    invoke<ToolSummary[]>("search", { q, limit, offset }),
  pending: (limit = 200) => invoke<ToolSummary[]>("pending", { limit }),
  detail: (id: number) => invoke<Tool | null>("tool_detail", { id }),
  review: (ids: number[], action: "accept" | "reject") =>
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
