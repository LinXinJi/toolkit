import { useCallback, useEffect, useRef, useState } from "react";
import {
  api,
  humanBytes,
  type IgnorePayload,
  type ImportPreview,
  type Kind,
  type ToolSummary,
} from "./api";

/**
 * 手动导入：给「我知道它是什么、扫描却看不见 / 被噪音淹了」的东西开一扇正门。
 *
 * 与 CLI 的 7 步向导同一套铁律（docs/04）：
 * · 先「识别」给预览——每个值都标了来源（PE 头 / 文件名 / 你手填）
 * · 预览里的命令行就是真执行的那一条，不是示意
 * · 只有点「写入库」才落库，且落库即 confirmed
 *
 * 第二个页签是扫描噪音规则：conda 的 activate*.bat、site-packages、
 * unins000.exe 这些不进审核队列，规则存在设置里，随时能改。
 */

interface Props {
  /** 从窗口外拖进来的路径（App 统一监听，这里只负责消费） */
  droppedPath: string | null;
  onDropConsumed: () => void;
  onImported: (t: ToolSummary) => void;
  /** 批量改了库（清理噪音）后让上层刷新计数/列表 */
  onDataChanged: () => void;
  onClose: () => void;
  notify: (msg: string) => void;
}

const KINDS: { k: Kind; label: string }[] = [
  { k: "exe", label: "GUI 程序" },
  { k: "cli", label: "命令行" },
  { k: "script", label: "脚本" },
  { k: "shortcut", label: "快捷方式" },
  { k: "msix", label: "UWP/商店" },
  { k: "url", label: "链接" },
  { k: "plugin", label: "其它" },
];

const SHELLS = [
  { v: "none", label: "直接执行（none）" },
  { v: "cmd", label: "cmd /c" },
  { v: "powershell", label: "powershell" },
];

/** 空白分隔 + 引号保护：`"C:\a b\x.txt" --flag` → 两个参数 */
export function splitArgs(raw: string): string[] {
  const out: string[] = [];
  let cur = "";
  let quote: string | null = null;
  for (const ch of raw) {
    if (quote) {
      if (ch === quote) quote = null;
      else cur += ch;
    } else if (ch === '"' || ch === "'") {
      quote = ch;
    } else if (/\s/.test(ch)) {
      if (cur) {
        out.push(cur);
        cur = "";
      }
    } else {
      cur += ch;
    }
  }
  if (cur) out.push(cur);
  return out;
}

function quoteIfNeeded(s: string): string {
  return s.includes(" ") || s.includes("\t") ? `"${s}"` : s;
}

/** 与后端 toolkit_launch::command_of 一致的命令行拼装（只给人看） */
function previewCommand(exe: string, args: string[], shell: string): string {
  const a = args.filter(Boolean);
  if (!exe) return "";
  if (shell === "cmd") return ["cmd", "/c", exe, ...a].map(quoteIfNeeded).join(" ");
  if (shell === "powershell") {
    const isPs1 = exe.toLowerCase().endsWith(".ps1");
    return [
      "powershell",
      "-NoProfile",
      "-ExecutionPolicy",
      "Bypass",
      isPs1 ? "-File" : "-Command",
      exe,
      ...a,
    ]
      .map(quoteIfNeeded)
      .join(" ");
  }
  return [exe, ...a].map(quoteIfNeeded).join(" ");
}

function linesToArray(s: string): string[] {
  return s
    .split("\n")
    .map((x) => x.trim())
    .filter(Boolean);
}

export default function ImportPanel({
  droppedPath,
  onDropConsumed,
  onImported,
  onDataChanged,
  onClose,
  notify,
}: Props) {
  const [tab, setTab] = useState<"new" | "ignore">("new");

  // ── 新建表单 ──
  const [path, setPath] = useState("");
  const [preview, setPreview] = useState<ImportPreview | null>(null);
  const [probing, setProbing] = useState(false);
  const [name, setName] = useState("");
  const [kind, setKind] = useState<Kind>("exe");
  const [version, setVersion] = useState("");
  const [args, setArgs] = useState("");
  const [cwd, setCwd] = useState("");
  const [shell, setShell] = useState("none");
  const [elevate, setElevate] = useState(false);
  const [descShort, setDescShort] = useState("");
  const [descLong, setDescLong] = useState("");
  const [saving, setSaving] = useState(false);
  /** 刚导入成功的记录：面板不自动关，方便连着导下一个，同时明确告诉你写进去的是什么 */
  const [last, setLast] = useState<ToolSummary | null>(null);
  const pathRef = useRef<HTMLInputElement>(null);

  const fillFromPreview = useCallback((p: ImportPreview) => {
    setPreview(p);
    setPath(p.path);
    setName(p.name);
    setKind(p.kind);
    setVersion(p.version ?? "");
    setCwd(p.cwd ?? "");
    setShell(p.shell);
    setDescShort(p.desc_short ?? "");
    setArgs("");
  }, []);

  const probe = useCallback(
    async (raw: string) => {
      const p = raw.trim();
      if (!p) return;
      setProbing(true);
      try {
        const got = await api.probeImport(p);
        fillFromPreview(got);
        if (got.warnings.length) notify(got.warnings[0]);
      } catch (e) {
        setPreview(null);
        notify(`识别失败：${String(e)}`);
      } finally {
        setProbing(false);
      }
    },
    [fillFromPreview, notify],
  );

  // 拖进来的路径：自动识别
  useEffect(() => {
    if (!droppedPath) return;
    setTab("new");
    void probe(droppedPath);
    onDropConsumed();
  }, [droppedPath, probe, onDropConsumed]);

  const doImport = useCallback(async () => {
    if (!preview || preview.is_dir) return;
    if (!name.trim()) {
      notify("名称不能为空");
      return;
    }
    setSaving(true);
    try {
      const saved = await api.importTool({
        path: preview.path,
        name: name.trim(),
        kind,
        args: splitArgs(args),
        cwd: cwd.trim() || null,
        shell,
        elevate,
        desc_short: descShort.trim() || null,
        desc_long: descLong.trim() || null,
        version: version.trim() || null,
      });
      onImported(saved);
      setLast(saved);
      notify(`已导入：#${saved.id} ${saved.name}`);
      // 表单清空，方便连着导下一个（写库已发生，UI 不该还停在上一条）
      setPreview(null);
      setPath("");
      setName("");
      setVersion("");
      setArgs("");
      setDescShort("");
      setDescLong("");
      setElevate(false);
      pathRef.current?.focus();
    } catch (e) {
      notify(`导入失败：${String(e)}`);
    } finally {
      setSaving(false);
    }
  }, [
    preview,
    name,
    kind,
    args,
    cwd,
    shell,
    elevate,
    descShort,
    descLong,
    version,
    onImported,
    notify,
  ]);

  // ── 忽略规则 ──
  const [rules, setRules] = useState<IgnorePayload | null>(null);
  const [dirs, setDirs] = useState("");
  const [names, setNames] = useState("");
  const [paths, setPaths] = useState("");
  const [savingRules, setSavingRules] = useState(false);
  const [purging, setPurging] = useState(false);

  const applyRules = useCallback((p: IgnorePayload) => {
    setRules(p);
    setDirs(p.rules.dirs.join("\n"));
    setNames(p.rules.names.join("\n"));
    setPaths(p.rules.paths.join("\n"));
  }, []);

  useEffect(() => {
    if (tab !== "ignore") return;
    let cancelled = false;
    void api
      .ignoreRules()
      .then((p) => {
        if (!cancelled) applyRules(p);
      })
      .catch((e) => notify(`读取忽略规则失败：${String(e)}`));
    return () => {
      cancelled = true;
    };
  }, [tab, applyRules, notify]);

  const saveRules = useCallback(async () => {
    setSavingRules(true);
    try {
      const p = await api.setIgnoreRules(linesToArray(dirs), linesToArray(names), linesToArray(paths));
      applyRules(p);
      notify(`规则已保存：目录 ${p.rules.dirs.length} · 名字 ${p.rules.names.length} · 路径 ${p.rules.paths.length}`);
    } catch (e) {
      notify(`保存失败：${String(e)}`);
    } finally {
      setSavingRules(false);
    }
  }, [dirs, names, paths, applyRules, notify]);

  const purge = useCallback(async () => {
    setPurging(true);
    try {
      const p = await api.purgePendingNoise();
      applyRules(p);
      // 待确认/已丢弃计数都变了，左上角数字与列表得跟上
      onDataChanged();
      notify(`已按规则清理待确认噪音；剩余待确认 ${p.pending} 条`);
    } catch (e) {
      notify(`清理失败：${String(e)}`);
    } finally {
      setPurging(false);
    }
  }, [applyRules, notify, onDataChanged]);

  const cmd = previewCommand(preview?.path ?? "", splitArgs(args), shell);

  return (
    <div className="import">
      <div className="import-head">
        <div className="tabs">
          <div className={`tab ${tab === "new" ? "active" : ""}`} onClick={() => setTab("new")}>
            新建工具
          </div>
          <div
            className={`tab ${tab === "ignore" ? "active" : ""}`}
            onClick={() => setTab("ignore")}
          >
            扫描忽略规则
          </div>
        </div>
        <button className="link" onClick={onClose} title="关闭（Esc）">
          关闭
        </button>
      </div>

      {tab === "new" && (
        <div className="import-body">
          {last && (
            <div className="import-done">
              ✓ 已写入 <b>#{last.id}</b> {last.name}
              <button className="link" onClick={onClose}>
                看看它（Esc）
              </button>
              <button className="link" onClick={() => setLast(null)}>
                继续导入
              </button>
            </div>
          )}
          <div className="field">
            <label>文件路径（粘贴，或把 exe / 脚本拖进窗口）</label>
            <div className="row-inline">
              <input
                ref={pathRef}
                autoFocus
                className="mono"
                placeholder="D:\Tools\my-tool\tool.exe 或 %USERPROFILE%\bin\deploy.ps1"
                value={path}
                onChange={(e) => setPath(e.target.value)}
                onKeyDown={(e) => {
                  if (e.key === "Enter") void probe(path);
                }}
              />
              <button onClick={() => void probe(path)} disabled={probing || !path.trim()}>
                {probing ? "识别中…" : "识别"}
              </button>
            </div>
            <div className="hint">
              支持 <span className="mono">%VAR%</span> 与带引号的路径；只读文件头，不执行任何程序。
            </div>
          </div>

          {preview && (
            <>
              <dl className="kv">
                <dt>状态</dt>
                <dd>
                  {preview.exists ? "存在 ✔" : "不存在 ✘"} ·{" "}
                  {preview.size_bytes != null ? humanBytes(preview.size_bytes) : "–"}
                  {preview.head_hash ? ` · 指纹 ${preview.head_hash.slice(0, 12)}…` : ""}
                </dd>
                <dt>PE 信息</dt>
                <dd>
                  {preview.is_dir
                    ? "（目录，不是单个工具）"
                    : `${preview.arch ?? "–"} / ${preview.subsystem ?? "–"}`}
                  {preview.signed ? " · 有签名" : ""}
                </dd>
                <dt>厂商</dt>
                <dd>{preview.vendor ?? "–"}</dd>
                <dt>当前判定</dt>
                <dd>
                  {KINDS.find((k) => k.k === preview.kind)?.label ?? preview.kind}（
                  {preview.kind}）
                </dd>
              </dl>

              {preview.warnings.length > 0 && (
                <ul className="warns">
                  {preview.warnings.map((w) => (
                    <li key={w}>{w}</li>
                  ))}
                </ul>
              )}
            </>
          )}

          <div className="grid2">
            <div className="field">
              <label>显示名称</label>
              <input value={name} onChange={(e) => setName(e.target.value)} placeholder="必填" />
            </div>
            <div className="field">
              <label>类型</label>
              <select value={kind} onChange={(e) => setKind(e.target.value as Kind)}>
                {KINDS.map((k) => (
                  <option key={k.k} value={k.k}>
                    {k.label}
                  </option>
                ))}
              </select>
            </div>
            <div className="field">
              <label>版本（留空 = 用 PE 资源的）</label>
              <input value={version} onChange={(e) => setVersion(e.target.value)} />
            </div>
            <div className="field">
              <label>启动方式</label>
              <select value={shell} onChange={(e) => setShell(e.target.value)}>
                {SHELLS.map((s) => (
                  <option key={s.v} value={s.v}>
                    {s.label}
                  </option>
                ))}
              </select>
            </div>
            <div className="field span2">
              <label>启动参数（空格分隔，带空格的参数用引号）</label>
              <input
                className="mono"
                value={args}
                onChange={(e) => setArgs(e.target.value)}
                placeholder="--port 8080 或 -NoLogo"
              />
            </div>
            <div className="field span2">
              <label>工作目录（留空 = 程序所在目录）</label>
              <input className="mono" value={cwd} onChange={(e) => setCwd(e.target.value)} />
            </div>
            <div className="field">
              <label>一句话描述</label>
              <input
                value={descShort}
                onChange={(e) => setDescShort(e.target.value)}
                placeholder="可选，之后 AI 也能补"
              />
            </div>
            <div className="field">
              <label className="checkbox">
                <input
                  type="checkbox"
                  checked={elevate}
                  onChange={(e) => setElevate(e.target.checked)}
                />
                以管理员身份启动
              </label>
            </div>
            <div className="field span2">
              <label>长描述（可选）</label>
              <textarea
                rows={2}
                value={descLong}
                onChange={(e) => setDescLong(e.target.value)}
              />
            </div>
          </div>

          <div className="cmd-block">
            <span className="lbl">将执行</span>
            <div className="cmd">{cmd || "（先识别一个文件）"}</div>
          </div>

          <div className="actions">
            <button
              className="primary"
              onClick={() => void doImport()}
              disabled={saving || !preview || preview.is_dir || !name.trim()}
            >
              {saving ? "写入中…" : preview?.existing_id ? "更新这条记录" : "写入库"}
            </button>
            <button
              onClick={() => {
                setPreview(null);
                setPath("");
                pathRef.current?.focus();
              }}
            >
              清空
            </button>
            <span className="hint">
              写入即 <span className="mono">confirmed</span>
              （你亲手确认过）；反悔可到「已收录」里丢弃。
            </span>
          </div>
        </div>
      )}

      {tab === "ignore" && (
        <div className="import-body">
          <div className="hint">
            命中的东西<b>不进待确认队列</b>：目录名整棵跳过、文件名只跳那个文件、路径按前缀整片跳过。
            支持通配符 <span className="mono">*</span> 与 <span className="mono">?</span>，一行一条。
          </div>

          <div className="field">
            <label>目录名（命中则整棵子树不遍历）</label>
            <textarea
              className="mono"
              rows={5}
              value={dirs}
              onChange={(e) => setDirs(e.target.value)}
              placeholder="site-packages"
            />
          </div>
          <div className="field">
            <label>文件名 / 词干（命中则跳过该文件）</label>
            <textarea
              className="mono"
              rows={4}
              value={names}
              onChange={(e) => setNames(e.target.value)}
              placeholder="activate*"
            />
          </div>
          <div className="field">
            <label>绝对路径前缀（例如整个 conda 根目录）</label>
            <textarea
              className="mono"
              rows={3}
              value={paths}
              onChange={(e) => setPaths(e.target.value)}
              placeholder="C:\ProgramData\miniconda3"
            />
          </div>

          <div className="actions">
            <button className="primary" onClick={() => void saveRules()} disabled={savingRules}>
              {savingRules ? "保存中…" : "保存规则"}
            </button>
            <button
              onClick={() => {
                if (!rules) return;
                setDirs(rules.defaults.dirs.join("\n"));
                setNames(rules.defaults.names.join("\n"));
                setPaths(rules.defaults.paths.join("\n"));
              }}
              disabled={!rules}
            >
              恢复默认
            </button>
          </div>

          <div className="purge">
            <div>
              待确认队列里被现有规则命中的：
              <b>{rules ? rules.matched : "–"}</b> / {rules ? rules.pending : "–"} 条
              <div className="hint">
                清理 = 打成「已丢弃」墓碑（保留记录、随时可恢复），不是物理删除；下次扫描也不会冒出来。
              </div>
            </div>
            <button
              onClick={() => void purge()}
              disabled={purging || !rules || rules.matched === 0}
              title={rules && rules.matched === 0 ? "当前没有命中的草稿" : "按规则清理"}
            >
              {purging ? "清理中…" : "清理命中的待确认"}
            </button>
          </div>
        </div>
      )}
    </div>
  );
}
