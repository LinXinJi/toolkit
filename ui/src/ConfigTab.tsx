import { useCallback, useEffect, useState } from "react";
import {
  api,
  humanBytes,
  type ConfigCandidate,
  type ConfigPreview,
  type ConfigRow,
  type SnapshotRow,
} from "./api";

/**
 * 工具详情里的「配置」页签：登记 / 预览（敏感掩码）/ 快照 / diff / 还原。
 *
 * 三条约束（docs/04 §5）都在界面上有对应体现：
 * 1. **登记靠点名**：扫描不会自动登记；候选只是「建议」，要你逐条点
 * 2. **默认掩码**：敏感文件预览打码，看明文是二次确认的独立动作
 * 3. **还原可撤销**：后端还原前会自动拍兜底快照，界面把那张快照 id 告诉你
 */

const REASON_LABEL: Record<string, string> = {
  manual: "手动",
  auto: "自动",
  pre_edit: "编辑前",
  pre_restore: "还原前",
};

function fmtTime(ms: number): string {
  const d = new Date(ms);
  const p = (n: number) => String(n).padStart(2, "0");
  return `${d.getMonth() + 1}-${p(d.getDate())} ${p(d.getHours())}:${p(d.getMinutes())}`;
}

/** 目录型配置的名称取最后两段，文件型取文件名 */
function shortName(p: string): string {
  const parts = p.split(/[\\/]+/).filter(Boolean);
  return parts.slice(-1)[0] ?? p;
}

type Panel =
  | { kind: "preview"; text: string; masked: boolean; isDir: boolean }
  | { kind: "diff"; text: string }
  | { kind: "message"; text: string }
  | null;

export default function ConfigTab({ toolId }: { toolId: number }) {
  const [configs, setConfigs] = useState<ConfigRow[]>([]);
  const [active, setActive] = useState<number | null>(null);
  const [preview, setPreview] = useState<ConfigPreview | null>(null);
  const [snapshots, setSnapshots] = useState<SnapshotRow[]>([]);
  const [panel, setPanel] = useState<Panel>(null);
  const [notice, setNotice] = useState("");
  const [busy, setBusy] = useState(false);

  const [candidates, setCandidates] = useState<ConfigCandidate[] | null>(null);
  const [candBusy, setCandBusy] = useState(false);
  /** 「显示明文」的二次确认状态 */
  const [confirmRaw, setConfirmRaw] = useState(false);
  /** 「还原」的二次确认：记住正要还原哪个快照 */
  const [confirmRestore, setConfirmRestore] = useState<number | null>(null);

  const loadOne = useCallback(
    async (id: number) => {
      const [pv, snaps] = await Promise.all([
        api.configPreview(id, false),
        api.configSnapshots(id),
      ]);
      setPreview(pv);
      setSnapshots(snaps);
      setPanel({ kind: "preview", text: pv.masked, masked: pv.sensitive, isDir: pv.is_dir });
      setConfirmRaw(false);
      setConfirmRestore(null);
    },
    [],
  );

  const reload = useCallback(
    async (keep?: number | null) => {
      try {
        const list = await api.toolConfigs(toolId);
        setConfigs(list);
        const want = keep ?? list[0]?.id ?? null;
        setActive(want);
        if (want != null) await loadOne(want);
        else {
          setPreview(null);
          setSnapshots([]);
          setPanel(null);
        }
      } catch (e) {
        setNotice(`读取配置失败：${String(e)}`);
      }
    },
    [toolId, loadOne],
  );

  useEffect(() => {
    void reload(null);
    // 换工具时清掉候选，避免把上一个工具的候选拿来点
    setCandidates(null);
    setNotice("");
  }, [reload]);

  const pick = useCallback(
    async (id: number) => {
      setActive(id);
      setNotice("");
      try {
        await loadOne(id);
      } catch (e) {
        setNotice(`读取配置失败：${String(e)}`);
      }
    },
    [loadOne],
  );

  const findCandidates = useCallback(async () => {
    setCandBusy(true);
    setNotice("");
    try {
      const list = await api.configCandidates(toolId);
      setCandidates(list);
      setNotice(
        list.length === 0
          ? "没找到明显候选：同目录没有配置文件，用户目录也没有同名约定位置"
          : `找到 ${list.length} 个候选（同目录 / 用户目录约定位置），勾选后逐条登记`,
      );
    } catch (e) {
      setNotice(`候选探测失败：${String(e)}`);
    } finally {
      setCandBusy(false);
    }
  }, [toolId]);

  const register = useCallback(
    async (path: string) => {
      setBusy(true);
      try {
        const row = await api.configRegister(toolId, path, null);
        setNotice(`已登记 #${row.id}（${row.sensitive ? "疑似含机密，预览将掩码" : "已拍首张快照"}）`);
        setCandidates((prev) =>
          prev ? prev.map((c) => (c.path === path ? { ...c, registered: true } : c)) : prev,
        );
        await reload(row.id);
      } catch (e) {
        setNotice(`登记失败：${String(e)}`);
      } finally {
        setBusy(false);
      }
    },
    [toolId, reload],
  );

  const takeSnapshot = useCallback(async () => {
    if (active == null) return;
    setBusy(true);
    try {
      const snaps = await api.configSnapshot(active, null);
      setSnapshots(snaps);
      setNotice(`已拍快照：共 ${snaps.length} 张（只保留最近 20 张）`);
      // 快照数变了，列表里的角标要跟着更新
      const list = await api.toolConfigs(toolId);
      setConfigs(list);
    } catch (e) {
      setNotice(`拍快照失败：${String(e)}`);
    } finally {
      setBusy(false);
    }
  }, [active, toolId]);

  const diff = useCallback(async () => {
    if (active == null) return;
    setBusy(true);
    try {
      const text = await api.configDiff(active);
      setPanel({ kind: "diff", text });
    } catch (e) {
      setNotice(`对比失败：${String(e)}`);
    } finally {
      setBusy(false);
    }
  }, [active]);

  const showRaw = useCallback(async () => {
    if (active == null) return;
    if (!confirmRaw) {
      setConfirmRaw(true);
      return;
    }
    setBusy(true);
    try {
      const pv = await api.configPreview(active, true);
      setPreview(pv);
      setPanel({
        kind: "preview",
        text: pv.raw ?? pv.masked,
        masked: false,
        isDir: pv.is_dir,
      });
      setConfirmRaw(false);
    } catch (e) {
      setNotice(`读取明文失败：${String(e)}`);
    } finally {
      setBusy(false);
    }
  }, [active, confirmRaw]);

  const restore = useCallback(
    async (snapId: number) => {
      if (active == null) return;
      if (confirmRestore !== snapId) {
        setConfirmRestore(snapId);
        return;
      }
      setBusy(true);
      try {
        const msg = await api.configRestore(active, snapId);
        setConfirmRestore(null);
        await loadOne(active);
        setNotice(msg);
      } catch (e) {
        setNotice(`还原失败：${String(e)}`);
      } finally {
        setBusy(false);
      }
    },
    [active, confirmRestore, loadOne],
  );

  const current = configs.find((c) => c.id === active) ?? null;

  return (
    <div className="tabbody">
      <div className="tabbar">
        <span className="grow">
          {configs.length > 0 ? `${configs.length} 个配置` : "未登记配置"}
        </span>
        <button onClick={() => void findCandidates()} disabled={candBusy || busy}>
          {candBusy ? "探测中…" : "查找候选"}
        </button>
      </div>

      {notice && <div className="tabnotice">{notice}</div>}

      {configs.length === 0 ? (
        <div className="docempty">
          <span className="glyph">⚙</span>
          <h3>没有登记过配置文件</h3>
          <p>这个工具可以挂多个配置文件（或整个配置目录），之后就能快照、看 diff、随时还原。</p>
          <ul>
            <li>「查找候选」：扫程序同目录 + 用户名下的同名约定位置，只读、不写库</li>
            <li>含 key/token 的文件会被自动标记敏感，预览默认打码</li>
            <li>登记时自动拍首张快照，之后每次还原前也会先兜底备份</li>
          </ul>
          <button className="primary" onClick={() => void findCandidates()} disabled={candBusy}>
            {candBusy ? "探测中…" : "查找候选"}
          </button>
          <div className="note">
            也可以自己粘贴路径 —— 候选列表下方支持手动登记（含 <code>%APPDATA%</code> 这类变量）。
          </div>
        </div>
      ) : (
        <>
          <div className="cfglist">
            {configs.map((c) => (
              <div
                key={c.id}
                className={`cfgrow ${active === c.id ? "sel" : ""}`}
                onClick={() => void pick(c.id)}
                title={c.path}
              >
                <span className={`cfgdirty ${c.exists ? "" : "missing"}`} />
                <span className="cfgname">{shortName(c.path)}</span>
                {c.fmt && <span className="cfgtag">{c.fmt}</span>}
                {c.kind === "dir" && <span className="cfgtag">目录</span>}
                {c.sensitive && (
                  <span className="cfgtag warn" title="疑似含机密，预览默认打码">
                    ⚠ 敏感
                  </span>
                )}
                <span className="cfgsnap" title="快照数">
                  {c.snapshots}
                </span>
              </div>
            ))}
          </div>

          {current && (
            <>
              <div className="cfgpath mono" title={current.path}>
                {current.path}
                <button
                  className="link"
                  onClick={() => void api.configOpen(current.id).catch((e) => setNotice(String(e)))}
                >
                  用系统程序打开
                </button>
              </div>

              <div className="cfgacts">
                <button onClick={() => void takeSnapshot()} disabled={busy}>
                  拍快照
                </button>
                <button onClick={() => void diff()} disabled={busy} title="最近快照 → 当前">
                  对比最近快照
                </button>
                {preview?.sensitive && (
                  <button
                    className={confirmRaw ? "primary" : undefined}
                    onClick={() => void showRaw()}
                    disabled={busy}
                  >
                    {confirmRaw ? "确认显示明文？" : "显示明文"}
                  </button>
                )}
                {panel?.kind === "preview" && !panel.masked && (
                  <button onClick={() => void loadOne(current.id).then(() => undefined)}>
                    恢复掩码
                  </button>
                )}
              </div>

              {panel && (
                <div className="cfgpane">
                  {panel.kind === "preview" && (
                    <>
                      <div className="cfgpane-head">
                        {panel.isDir
                          ? "目录结构（最多 3 层）"
                          : panel.masked
                            ? "内容（敏感值已掩码）"
                            : "内容（明文）"}
                      </div>
                      <pre className="cfgpane-body mono">{panel.text}</pre>
                    </>
                  )}
                  {panel.kind === "diff" && (
                    <>
                      <div className="cfgpane-head">与最近快照的差异</div>
                      <pre className="cfgpane-body mono diff">
                        {panel.text.split("\n").map((line, i) => (
                          <span
                            key={i}
                            className={
                              line.startsWith("+") && !line.startsWith("+++")
                                ? "add"
                                : line.startsWith("-") && !line.startsWith("---")
                                  ? "del"
                                  : line.startsWith("@@")
                                    ? "hunk"
                                    : undefined
                            }
                          >
                            {line}
                            {"\n"}
                          </span>
                        ))}
                      </pre>
                    </>
                  )}
                  {panel.kind === "message" && <div className="muted">{panel.text}</div>}
                </div>
              )}

              <div className="snaphead">快照（最近 {snapshots.length} 张，只保留 20）</div>
              {snapshots.length === 0 ? (
                <div className="muted">还没有快照。点「拍快照」留一份当前状态。</div>
              ) : (
                <div className="snapwrap">
                  {snapshots.map((s) => (
                    <div key={s.id} className="snaprow">
                      <span className="snapid">#{s.id}</span>
                      <span className="snaptime">{fmtTime(s.taken_at)}</span>
                      <span className="snapreason">{REASON_LABEL[s.reason] ?? s.reason}</span>
                      <span className="snapsize">
                        {s.bytes != null ? humanBytes(s.bytes) : "–"}
                      </span>
                      <button
                        className={confirmRestore === s.id ? "primary" : undefined}
                        onClick={() => void restore(s.id)}
                        disabled={busy}
                        title={s.note ?? "还原到这个快照（会先给当前状态兜底备份）"}
                      >
                        {confirmRestore === s.id ? "确认还原？" : "还原"}
                      </button>
                    </div>
                  ))}
                </div>
              )}
            </>
          )}
        </>
      )}

      {candidates && (
        <div className="candblock">
          <div className="snaphead">候选（只读探测，点「登记」才写库）</div>
          {candidates.length === 0 ? (
            <div className="muted">没有明显候选。可在下方手动登记一个路径。</div>
          ) : (
            candidates.map((c) => (
              <div key={c.path} className="candrow" title={c.path}>
                <span className="candpath">{shortName(c.path)}</span>
                <span className="candreason">{c.reason}</span>
                {c.kind === "dir" && <span className="cfgtag">目录</span>}
                {c.sensitive && <span className="cfgtag warn">⚠ 敏感</span>}
                {!c.exists && <span className="cfgtag">已不存在</span>}
                <button
                  onClick={() => void register(c.path)}
                  disabled={busy || c.registered || !c.exists}
                  title={c.registered ? "已经登记过" : "登记这个配置"}
                >
                  {c.registered ? "已登记" : "登记"}
                </button>
              </div>
            ))
          )}
          <ManualAdd busy={busy} onRegister={(p) => void register(p)} />
        </div>
      )}
    </div>
  );
}

/** 手动登记一行（候选没覆盖到的路径，比如自定义位置 / 带 %VAR% 的） */
function ManualAdd({
  busy,
  onRegister,
}: {
  busy: boolean;
  onRegister: (path: string) => void;
}) {
  const [value, setValue] = useState("");
  return (
    <div className="candadd">
      <input
        className="mono"
        placeholder="手动登记：D:\App\settings.json 或 %APPDATA%\App"
        value={value}
        onChange={(e) => setValue(e.target.value)}
        onKeyDown={(e) => {
          if (e.key === "Enter" && value.trim()) {
            onRegister(value);
            setValue("");
          }
        }}
      />
      <button
        disabled={busy || !value.trim()}
        onClick={() => {
          onRegister(value);
          setValue("");
        }}
      >
        登记
      </button>
    </div>
  );
}
