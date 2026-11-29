import { useCallback, useEffect, useRef, useState } from "react";
import { useVirtualizer } from "@tanstack/react-virtual";
import { listen } from "@tauri-apps/api/event";
import { getCurrentWebview } from "@tauri-apps/api/webview";
import DocTab from "./DocTab";
import AiTab from "./AiTab";
import ConfigTab from "./ConfigTab";
import ImportPanel from "./ImportPanel";
import {
  api,
  humanBytes,
  PROGRESS_EVENT,
  type EnvInfo,
  type Kind,
  type LaunchReport,
  type Progress,
  type Tool,
  type ToolSummary,
} from "./api";

/**
 * 视图与类型是两个独立维度，组合起来求交（不能互相覆盖）。
 *
 * 四个视图对应三种确认状态 + 星标：
 * · confirmed 已收录 = 你确认过的正式数据
 * · pending   待确认 = 扫描/AI 产出、尚未点头的草稿
 * · rejected  已丢弃 = 你明确拒绝的（墓碑，保留是为了重扫不再冒出来）
 * · fav       星标   = 已收录里加了星的
 */
type View = "confirmed" | "pending" | "rejected" | "fav";

const VIEW_LABEL: Record<View, string> = {
  confirmed: "已收录",
  pending: "待确认",
  rejected: "已丢弃",
  fav: "星标",
};

/** 视图行首的图标（纯字形，不引图标库） */
const VIEW_GLYPH: Record<View, string> = {
  confirmed: "✓",
  pending: "◔",
  rejected: "⊘",
  fav: "★",
};

/** 状态栏里只显示路径末两段，完整路径放 title */
function shortPath(p: string): string {
  const parts = p.split(/[\\/]+/).filter(Boolean);
  if (parts.length <= 2) return p;
  return `…\\${parts.slice(-2).join("\\")}`;
}

/** 组装后端查询串：视图 → review:/fav:，类型 → kind: */
function buildQuery(text: string, view: View, kindFilter: Kind | null): string {
  const parts = [text.trim()];
  if (view === "fav") {
    parts.push("fav:1");
  } else {
    // 必须显式写 review:——SearchQuery 默认只查 confirmed，
    // "全部"这种含糊说法正是之前让人误解的根源
    parts.push(`review:${view}`);
  }
  if (kindFilter) parts.push(`kind:${kindFilter}`);
  return parts.filter(Boolean).join(" ");
}

const KIND_ORDER: Kind[] = ["exe", "cli", "shortcut", "msix", "script", "url", "plugin"];

const KIND_LABEL: Record<Kind, string> = {
  exe: "GUI",
  cli: "命令行",
  shortcut: "快捷方式",
  msix: "UWP/商店",
  script: "脚本",
  url: "链接",
  plugin: "其它",
};

/** 列表一次最多取多少行：按类型计数是精确值，这里给足，避免"点进去少一截" */
const LIST_LIMIT = 2000;

/** 图标缓存：id → blob URL（null 表示确认没有图标，避免反复请求） */
const iconCache = new Map<number, string | null>();

function bytesOf(buf: ArrayBuffer | Uint8Array): Uint8Array {
  return buf instanceof Uint8Array ? buf : new Uint8Array(buf);
}

function RowIcon({ id, kind }: { id: number; kind: Kind }) {
  const [url, setUrl] = useState<string | null | undefined>(iconCache.get(id));

  useEffect(() => {
    if (iconCache.has(id)) {
      setUrl(iconCache.get(id));
      return;
    }
    let cancelled = false;
    void api
      .iconFor(id)
      .then((raw) => {
        const bytes = bytesOf(raw);
        let next: string | null = null;
        if (bytes.length > 0) {
          // 显式拷进一个真正的 ArrayBuffer：TS 5.7 起 Uint8Array<ArrayBufferLike>
          // 不再能直接当 BlobPart
          const ab = new ArrayBuffer(bytes.length);
          new Uint8Array(ab).set(bytes);
          next = URL.createObjectURL(new Blob([ab], { type: "image/bmp" }));
        }
        iconCache.set(id, next);
        if (!cancelled) setUrl(next);
      })
      .catch(() => {
        iconCache.set(id, null);
        if (!cancelled) setUrl(null);
      });
    return () => {
      cancelled = true;
    };
  }, [id]);

  if (!url) {
    // 没有图标就用类型首字当徽标，比空白好认
    return <span className={`badge b-${kind}`}>{KIND_LABEL[kind].slice(0, 1)}</span>;
  }
  return <img className="ico" src={url} width={16} height={16} alt="" />;
}

export default function App() {
  const [env, setEnv] = useState<EnvInfo | null>(null);
  const [query, setQuery] = useState("");
  const [view, setView] = useState<View>("confirmed");
  const [kindFilter, setKindFilter] = useState<Kind | null>(null);
  /** 「按类型」计数：由后端 GROUP BY 得出（精确，不受分页影响） */
  const [kindCounts, setKindCounts] = useState<{ k: Kind; n: number }[]>([]);
  const [hits, setHits] = useState<ToolSummary[]>([]);
  const [selected, setSelected] = useState<number | null>(null);
  const [detail, setDetail] = useState<Tool | null>(null);
  const [notice, setNotice] = useState("");
  const [launchInfo, setLaunchInfo] = useState<LaunchReport | null>(null);
  /** 详情区页签：详情 / 配置 / 文档 / AI */
  const [detailTab, setDetailTab] = useState<"info" | "config" | "docs" | "ai">("info");
  /** 从 AI 引用跳转到某个文档时用 */
  const [focusDocId, setFocusDocId] = useState<number | null>(null);
  const [stages, setStages] = useState<Progress[]>([]);
  const [running, setRunning] = useState(false);
  /** 正在跑什么：scan = 目录扫描（进度未知），discover = 分阶段（进度可算） */
  const [runningKind, setRunningKind] = useState<"scan" | "discover" | null>(null);
  /** 本轮预期的阶段数，用来算百分比 */
  const [expectedStages, setExpectedStages] = useState(0);
  const [startedAt, setStartedAt] = useState<number | null>(null);
  const [clock, setClock] = useState(Date.now());
  const [scanPath, setScanPath] = useState("");
  const [reloadKey, setReloadKey] = useState(0);
  /** 事件通道是否可用：null=未知 true=正常 false=被拒（缺 capabilities 会 false） */
  const [eventsReady, setEventsReady] = useState<boolean | null>(null);
  /** 右侧是否处于「手动导入」面板（盖住详情区，不抢左栏） */
  const [importOpen, setImportOpen] = useState(false);
  /** 从窗口外拖进来的文件路径，交给 ImportPanel 消费 */
  const [droppedPath, setDroppedPath] = useState<string | null>(null);

  const searchRef = useRef<HTMLInputElement>(null);
  const listRef = useRef<HTMLDivElement>(null);

  const refreshEnv = useCallback(async () => {
    try {
      setEnv(await api.envInfo());
    } catch (e) {
      setNotice(`读取环境失败：${String(e)}`);
    }
  }, []);

  useEffect(() => {
    void refreshEnv();
  }, [refreshEnv]);

  // 进度事件：后台扫描/发现通过它推进度
  useEffect(() => {
    let cancelled = false;
    const un = listen<Progress>(PROGRESS_EVENT, (ev) => {
      setEventsReady(true);
      const p = ev.payload;
      setStages((prev) => {
        const next = prev.filter((s) => s.stage !== p.stage);
        next.push(p);
        return next;
      });
      if (p.finished && p.stage === "done") {
        setRunning(false);
        setRunningKind(null);
        setStartedAt(null);
        setNotice(p.message);
        void refreshEnv();
        // 扫描/发现产出的都是草稿，默认视图看不到 —— 自动切到待确认，
        // 否则用户会觉得"点了没反应"
        if (p.added > 0) {
          setView("pending");
          setKindFilter(null);
          setQuery("");
        }
        setReloadKey((k) => k + 1);
      }
    });
    // listen 失败（多半是缺 capabilities 权限）必须让用户看见，
    // 否则表现就是"一直卡在进行中"，极难排查
    void un.catch((e) => {
      if (cancelled) return;
      setEventsReady(false);
      setNotice(`事件通道不可用：${String(e)}（检查 src-tauri/capabilities 是否授予 core:default）`);
    });
    return () => {
      cancelled = true;
      void un.then((f) => f()).catch(() => {});
    };
  }, [refreshEnv]);

  // 运行期间每 500ms 刷新一次"已用时"
  useEffect(() => {
    if (!running) return;
    const id = window.setInterval(() => setClock(Date.now()), 500);
    return () => window.clearInterval(id);
  }, [running]);

  // 文件拖拽：Tauri 的 webview 会拦掉 HTML5 drop，必须走它的原生事件
  useEffect(() => {
    let unlisten: (() => void) | undefined;
    let cancelled = false;
    void getCurrentWebview()
      .onDragDropEvent((ev) => {
        if (ev.payload.type !== "drop") return;
        const paths = ev.payload.paths ?? [];
        if (!paths.length) return;
        setImportOpen(true);
        setDroppedPath(paths[0]);
        if (paths.length > 1) setNotice(`一次只导一个，已取第一个：${paths[0]}`);
      })
      .then((f) => {
        if (cancelled) f();
        else unlisten = f;
      })
      .catch(() => {
        // 拖拽不可用不影响其它入口（粘贴路径仍可用）
      });
    return () => {
      cancelled = true;
      unlisten?.();
    };
  }, []);

  // 兜底：如果后台线程异常、事件没回来，别让按钮永远变灰
  useEffect(() => {
    if (!running) return;
    const t = window.setTimeout(() => {
      setRunning(false);
      setNotice("后台任务超过 120 秒没有任何进展，已解除锁定（可重试，或用 CLI 看详细日志）");
    }, 120_000);
    return () => window.clearTimeout(t);
  }, [running, stages]);

  // 检索（120ms 防抖）
  useEffect(() => {
    let cancelled = false;
    const timer = window.setTimeout(async () => {
      try {
        const data = await api.search(buildQuery(query, view, kindFilter), LIST_LIMIT, 0);
        if (!cancelled) {
          setHits(data);
          setSelected((prev) =>
            prev && data.some((h) => h.id === prev) ? prev : data.length ? data[0].id : null,
          );
        }
      } catch (e) {
        if (!cancelled) setNotice(`检索失败：${String(e)}`);
      }
    }, 120);
    return () => {
      cancelled = true;
      window.clearTimeout(timer);
    };
  }, [query, view, kindFilter, reloadKey]);

  // 「按类型」计数：后端 GROUP BY 算，**和列表分页无关**。
  // 只跟「视图 + 搜索词」走，不跟 kindFilter 走（否则选中某类后其它类会消失）。
  useEffect(() => {
    let cancelled = false;
    const timer = window.setTimeout(async () => {
      try {
        const rows = await api.kindCounts(buildQuery(query, view, null));
        if (cancelled) return;
        const m = new Map<Kind, number>();
        for (const r of rows) m.set(r.kind, r.n);
        setKindCounts(KIND_ORDER.filter((k) => (m.get(k) ?? 0) > 0).map((k) => ({ k, n: m.get(k)! })));
      } catch {
        // 计数失败不该打断检索：面板保持上一次的数字即可
      }
    }, 160);
    return () => {
      cancelled = true;
      window.clearTimeout(timer);
    };
  }, [query, view, reloadKey]);

  useEffect(() => {
    if (selected == null) {
      setDetail(null);
      return;
    }
    let cancelled = false;
    setLaunchInfo(null);
    setDetailTab("info");
    setFocusDocId(null);
    void api
      .detail(selected)
      .then((d) => {
        if (!cancelled) setDetail(d);
      })
      .catch((e) => setNotice(`读取详情失败：${String(e)}`));
    return () => {
      cancelled = true;
    };
  }, [selected]);

  const move = useCallback(
    (delta: number) => {
      if (!hits.length) return;
      const idx = hits.findIndex((h) => h.id === selected);
      const next = Math.max(0, Math.min(hits.length - 1, (idx < 0 ? 0 : idx) + delta));
      setSelected(hits[next].id);
      listRef.current?.querySelector(`[data-idx="${next}"]`)?.scrollIntoView({ block: "nearest" });
    },
    [hits, selected],
  );

  const doLaunch = useCallback(
    async (execute: boolean) => {
      if (!detail?.id) return;
      try {
        const rep = await api.launch(detail.id, !execute);
        setLaunchInfo(rep);
        if (rep.executed) {
          setNotice(`已启动（pid=${rep.pid ?? "-"}）`);
          void refreshEnv();
        }
      } catch (e) {
        setNotice(`启动失败：${String(e)}`);
      }
    },
    [detail, refreshEnv],
  );

  /** 星标开关：detail 与列表都要跟着变，所以本地先改再落库 */
  const doFavorite = useCallback(async () => {
    if (!detail?.id) return;
    const next = !detail.favorite;
    try {
      await api.setFavorite(detail.id, next);
      setDetail({ ...detail, favorite: next });
      setNotice(next ? "已加星标（左栏「星标」视图里能筛出来）" : "已取消星标");
      setReloadKey((k) => k + 1);
      void refreshEnv();
    } catch (e) {
      setNotice(`星标失败：${String(e)}`);
    }
  }, [detail, refreshEnv]);

  const doReview = useCallback(
    async (action: "accept" | "reject" | "pending") => {
      if (!detail?.id) return;
      try {
        await api.review([detail.id], action);
        setNotice(
          action === "accept"
            ? "已收录，进入正式库"
            : action === "reject"
              ? "已丢弃（墓碑：重扫不会再冒出来，随时可恢复）"
              : "已恢复到待确认队列",
        );
        setReloadKey((k) => k + 1);
        setSelected(null);
        void refreshEnv();
      } catch (e) {
        setNotice(`审核失败：${String(e)}`);
      }
    },
    [detail, refreshEnv],
  );

  const startDiscover = useCallback(
    async (which: "all" | "registry" | "startmenu" | "apps") => {
      setStages([]);
      setRunning(true);
      setRunningKind("discover");
      setExpectedStages(which === "all" ? 4 : 1);
      setStartedAt(Date.now());
      setNotice("");
      try {
        await api.startDiscover(
          which === "all" || which === "registry",
          which === "all" || which === "startmenu",
          which === "all" || which === "apps",
          which === "all",
        );
      } catch (e) {
        setRunning(false);
        setNotice(`发现失败：${String(e)}`);
      }
    },
    [],
  );

  const startScan = useCallback(async () => {
    const p = scanPath.trim();
    if (!p) return;
    setStages([]);
    setRunning(true);
    setRunningKind("scan");
    setExpectedStages(0);
    setStartedAt(Date.now());
    setNotice("");
    try {
      await api.startScan(p, false);
    } catch (e) {
      setRunning(false);
      setNotice(`扫描失败：${String(e)}`);
    }
  }, [scanPath]);

  // 快捷键
  useEffect(() => {
    const onKey = (e: KeyboardEvent) => {
      if (e.ctrlKey && e.key.toLowerCase() === "k") {
        e.preventDefault();
        searchRef.current?.focus();
        searchRef.current?.select();
        return;
      }
      if (e.key === "Escape" && importOpen) {
        // 面板里可能正在填一半，Esc 只关门不落库（没点"写入库"就什么都没写）
        e.preventDefault();
        setImportOpen(false);
        return;
      }
      if (document.activeElement instanceof HTMLInputElement) {
        if (e.key === "ArrowDown") {
          e.preventDefault();
          move(1);
        } else if (e.key === "ArrowUp") {
          e.preventDefault();
          move(-1);
        } else if (e.key === "Enter" && document.activeElement === searchRef.current) {
          e.preventDefault();
          void doLaunch(e.ctrlKey);
        }
        return;
      }
      if (e.key === "ArrowDown" || e.key === "j") {
        e.preventDefault();
        move(1);
      } else if (e.key === "ArrowUp" || e.key === "k") {
        e.preventDefault();
        move(-1);
      } else if (e.key === "Enter" && detail) {
        e.preventDefault();
        void doLaunch(e.ctrlKey);
      } else if (e.key === "s" && detail) {
        // s = star：不给鼠标党也没关系，详情区有按钮
        e.preventDefault();
        void doFavorite();
      } else if (e.key === "/") {
        e.preventDefault();
        searchRef.current?.focus();
      }
    };
    window.addEventListener("keydown", onKey);
    return () => window.removeEventListener("keydown", onKey);
  }, [move, doLaunch, doFavorite, detail, importOpen]);

  const virtualizer = useVirtualizer({
    count: hits.length,
    getScrollElement: () => listRef.current,
    estimateSize: () => 34,
    overscan: 12,
  });

  /** 当前视图里到底有没有条目（不受搜索词/类型筛选影响） */
  const viewTotal =
    view === "pending"
      ? env?.counts.pending
      : view === "rejected"
        ? env?.counts.rejected
        : view === "fav"
          ? env?.counts.favorites
          : env?.counts.confirmed;
  const filtersOn = Boolean(query.trim()) || kindFilter != null;
  /** 视图里明明有条目，但被搜索词/类型筛掉了 —— 空列表时必须说清楚 */
  const hiddenByFilter = filtersOn && (viewTotal ?? 0) > 0;
  const clearFilters = () => {
    setQuery("");
    setKindFilter(null);
  };

  const statusLine =
    notice || (running ? "正在后台扫描，进度见上方…" : "Ctrl+K 搜索 · ↑↓ 选择 · Enter 预览命令 · Ctrl+Enter 执行");

  return (
    <div className="app">
      <div className="topbar">
        <span className="brand" title="Toolkit">
          TK
        </span>
        <div className="search-wrap">
          <span className="search-icon">⌕</span>
          <input
            ref={searchRef}
            className="search"
            placeholder="搜索工具（支持 kind:cli、tag:dev、fav:1）…"
            value={query}
            onChange={(e) => setQuery(e.target.value)}
          />
          <kbd className="kbd">Ctrl K</kbd>
        </div>
        <div className="chips">
          <span className="chip">
            已确认 <b>{env?.counts.confirmed ?? "–"}</b>
          </span>
          <span className="chip warn">
            待确认 <b>{env?.counts.pending ?? "–"}</b>
          </span>
          <span className="chip">
            {env?.journal ?? "–"} · {humanBytes(env?.db_bytes ?? 0)}
          </span>
        </div>
        <div className="topbar-actions">
          <button
            onClick={() => {
              setView("pending");
              setKindFilter(null);
              setQuery("");
            }}
            title="扫描/发现产出的草稿都在这里等点头"
          >
            审核队列
          </button>
          <button
            onClick={() => setImportOpen((v) => !v)}
            className={importOpen ? "primary" : undefined}
            title="手动导入 exe / 脚本（拖文件进窗口也行）"
          >
            手动导入
          </button>
          <button
            className="primary"
            onClick={() => void startDiscover("all")}
            disabled={running}
            title="注册表 + 开始菜单 + App 列表 + %PATH%（结果进待确认）"
          >
            发现已装软件
          </button>
        </div>
      </div>

      <div className="scanbar">
        <span className="lbl">扫描目录</span>
        <input
          className="scan-input"
          placeholder="例如 D:\Tools 或 C:\Program Files"
          value={scanPath}
          onChange={(e) => setScanPath(e.target.value)}
          onKeyDown={(e) => {
            if (e.key === "Enter") void startScan();
          }}
        />
        <button onClick={() => void startScan()} disabled={running || !scanPath.trim()}>
          开始扫描
        </button>
      </div>

      {filtersOn && (
        <div className="filterbar">
          <span className="filterbar-label">当前筛选</span>
          {query.trim() && (
            <button className="fchip" onClick={() => setQuery("")} title="清除搜索词">
              搜索：{query.trim()}
              <span className="fchip-x">✕</span>
            </button>
          )}
          {kindFilter && (
            <button
              className="fchip"
              onClick={() => setKindFilter(null)}
              title="清除类型筛选"
            >
              类型：{KIND_LABEL[kindFilter]}
              <span className="fchip-x">✕</span>
            </button>
          )}
          <span className="filterbar-note">
            左栏的数字是全库统计，不随筛选变化
          </span>
          <button className="link" onClick={clearFilters}>
            清除全部
          </button>
        </div>
      )}

      {(running || stages.length > 0) && (
        <div className="progress">
          <div className="progress-head">
            <span className="spinner">{running ? "进行中…" : "已完成"}</span>
            {startedAt != null && (
              <span className="elapsed">
                已用 {Math.max(0, Math.round((clock - startedAt) / 1000))} 秒
              </span>
            )}
            {!running && (
              <button className="cancel" onClick={() => setStages([])} title="收起结果">
                收起
              </button>
            )}
            {running && runningKind === "scan" && (
              <button
                className="cancel"
                onClick={() => {
                  void api.cancelScan().then((ok) => {
                    if (!ok) setNotice("当前没有可取消的扫描");
                  });
                }}
              >
                取消扫描
              </button>
            )}
          </div>

          {/* 进度条三态：
              · 运行中 + 目录扫描 → 总文件数未知，不定长滚动
              · 运行中 + 发现      → 按已完成阶段算百分比
              · 已完成              → 静态满条（绿色），不带动画 */}
          {running ? (
            <div className={`bar ${expectedStages > 0 ? "determinate" : "indeterminate"}`}>
              <div
                className="bar-fill"
                style={
                  expectedStages > 0
                    ? {
                        width: `${Math.min(
                          100,
                          (stages.filter((x) => x.finished && x.stage !== "done").length /
                            expectedStages) *
                            100,
                        )}%`,
                      }
                    : undefined
                }
              />
            </div>
          ) : (
            <div className="bar complete">
              <div className="bar-fill" style={{ width: "100%" }} />
            </div>
          )}

          {stages.map((s) => (
            <div key={s.stage} className={`stage ${s.finished ? "done" : "active"}`}>
              <span className="dot">{s.finished ? "✓" : "●"}</span>
              <span className="label">{s.label}</span>
              <span className="msg">{s.message}</span>
            </div>
          ))}
        </div>
      )}

      <div className="main">
        <div className="facets">
          <div className="facet-group">
            <div className="facet-title">视图</div>
            {(["confirmed", "pending", "rejected", "fav"] as View[]).map((v) => {
              const count =
                v === "confirmed"
                  ? env?.counts.confirmed
                  : v === "pending"
                    ? env?.counts.pending
                    : v === "rejected"
                      ? env?.counts.rejected
                      : undefined;
              return (
                <div
                  key={v}
                  className={`facet v-${v} ${view === v ? "active" : ""}`}
                  onClick={() => setView(v)}
                  title={
                    v === "confirmed"
                      ? "你确认过的正式数据"
                      : v === "pending"
                        ? "扫描/AI 产生、尚未确认的草稿"
                        : v === "rejected"
                          ? "你明确拒绝的（保留为墓碑，重扫不会再冒出来）"
                          : "已收录里加了星的"
                  }
                >
                  <span className="facet-ico">{VIEW_GLYPH[v]}</span>
                  <span className="facet-label">{VIEW_LABEL[v]}</span>
                  {count != null && count > 0 && <span className="n">{count}</span>}
                </div>
              );
            })}
          </div>

          <div className="facet-group">
            <div className="facet-title">
              按类型
              {kindFilter && (
                <span
                  className="clear"
                  onClick={() => setKindFilter(null)}
                  title="清除类型筛选"
                >
                  清除
                </span>
              )}
            </div>
            {kindCounts.length === 0 && <div className="facet-empty">（当前视图没有类型）</div>}
            {kindCounts.map(({ k, n }) => (
              <div
                key={k}
                className={`facet kind k-${k} ${kindFilter === k ? "active" : ""}`}
                onClick={() => setKindFilter(kindFilter === k ? null : k)}
                title={`只显示「${KIND_LABEL[k]}」，再点一次取消`}
              >
                <span className="facet-dot" />
                <span className="facet-label">{KIND_LABEL[k]}</span>
                <span className="n">{n}</span>
              </div>
            ))}
          </div>
        </div>

        <div className="list" ref={listRef}>
          {hits.length === 0 ? (
            <div className="empty">
              {kindFilter ? (
                <div className="emptycard">
                  <span className="glyph">◍</span>
                  <h3>
                    「{VIEW_LABEL[view]}」里没有{KIND_LABEL[kindFilter]}
                  </h3>
                  <p>当前视图叠了类型筛选，可能筛得太窄了。</p>
                  <div className="emptyacts">
                    <button onClick={() => setKindFilter(null)}>清除类型筛选</button>
                    <button onClick={() => setView("confirmed")}>回到已收录</button>
                  </div>
                </div>
              ) : hiddenByFilter ? (
                <div className="emptycard">
                  <span className="glyph">⛃</span>
                  <h3>
                    「{VIEW_LABEL[view]}」里有 {viewTotal} 条，但当前筛选一条都不剩
                  </h3>
                  <p>
                    左栏的数字是全库统计，而列表同时套了筛选条件：
                    {query.trim() ? `搜索词「${query.trim()}」` : ""}
                    {query.trim() && kindFilter ? " + " : ""}
                    {kindFilter ? `类型「${KIND_LABEL[kindFilter]}」` : ""}。
                  </p>
                  <div className="emptyacts">
                    <button className="primary" onClick={clearFilters}>
                      清除筛选
                    </button>
                    <button
                      onClick={() => {
                        setView("pending");
                        clearFilters();
                      }}
                    >
                      去待确认
                    </button>
                  </div>
                </div>
              ) : view === "rejected" ? (
                <div className="emptycard">
                  <span className="glyph">⊘</span>
                  <h3>还没有丢弃任何条目</h3>
                  <p>
                    在「待确认」里点「丢弃」的会出现在这里。它们是<b>墓碑</b>：记录保留、
                    下次重扫不会再冒出来，随时可以恢复。
                  </p>
                  <div className="emptyacts">
                    <button onClick={() => setView("pending")}>去待确认</button>
                  </div>
                </div>
              ) : view === "pending" ? (
                <div className="emptycard">
                  <span className="glyph">◔</span>
                  <h3>没有待确认的草稿</h3>
                  <p>扫描和发现产出的东西会先落到这里，等你逐条点头才进正式库。</p>
                  <ul className="ways">
                    <li>
                      <b>发现已装软件</b>：注册表卸载表 + 开始菜单 + App 列表 + %PATH%
                    </li>
                    <li>
                      <b>扫描目录</b>：在上方输入框填 <code>D:\Tools</code> 这类路径
                    </li>
                    <li>
                      <b>手动导入</b>：把 exe / 自己写的脚本拖进窗口
                    </li>
                  </ul>
                  <div className="emptyacts">
                    <button
                      className="primary"
                      onClick={() => void startDiscover("all")}
                      disabled={running}
                    >
                      发现已装软件
                    </button>
                    <button onClick={() => setImportOpen(true)}>手动导入</button>
                  </div>
                </div>
              ) : (
                <div className="emptycard">
                  <span className="glyph">⌕</span>
                  <h3>{query.trim() ? "没有匹配的工具" : "库里还没有工具"}</h3>
                  {query.trim() ? (
                    <p>
                      没搜到「<b>{query.trim()}</b>」。草稿不参与搜索——刚扫进来的东西还在待确认里等你点头。
                    </p>
                  ) : (
                    <p>先让 Toolkit 认识你的工具。三条路，随便挑一条：</p>
                  )}

                  {(env?.counts.pending ?? 0) > 0 && (
                    <div className="callout">
                      <span className="callout-dot" />
                      <div className="callout-body">
                        <div>
                          还有 <b>{env?.counts.pending}</b> 条草稿未确认
                        </div>
                        <div className="callout-sub">
                          草稿不进搜索结果，确认后才会出现在「已收录」里
                        </div>
                      </div>
                      <button
                        className="primary"
                        onClick={() => {
                          setView("pending");
                          setKindFilter(null);
                          setQuery("");
                        }}
                      >
                        去待确认
                      </button>
                    </div>
                  )}

                  <ul className="ways">
                    <li>
                      <b>发现已装软件</b>：注册表卸载表 + 开始菜单 + App 列表 + %PATH%
                    </li>
                    <li>
                      <b>扫描目录</b>：在上方输入框填 <code>D:\Tools</code> 这类路径
                    </li>
                    <li>
                      <b>手动导入</b>：把 exe / 自己写的脚本拖进窗口
                    </li>
                  </ul>

                  <div className="emptyacts">
                    <button
                      className="primary"
                      onClick={() => void startDiscover("all")}
                      disabled={running}
                    >
                      发现已装软件
                    </button>
                    <button onClick={() => setImportOpen(true)}>手动导入</button>
                    <span className="emptyhint">
                      <kbd className="kbd">Ctrl K</kbd> 换个词继续搜
                    </span>
                  </div>
                </div>
              )}
            </div>
          ) : (
            <div style={{ height: virtualizer.getTotalSize(), position: "relative" }}>
              {virtualizer.getVirtualItems().map((vi) => {
                const h = hits[vi.index];
                return (
                  <div
                    key={h.id}
                    data-idx={vi.index}
                    className={`row ${selected === h.id ? "sel" : ""}`}
                    style={{
                      position: "absolute",
                      top: 0,
                      left: 0,
                      right: 0,
                      transform: `translateY(${vi.start}px)`,
                    }}
                    onClick={() => setSelected(h.id)}
                    onDoubleClick={() => void doLaunch(false)}
                  >
                    <RowIcon id={h.id} kind={h.kind} />
                    <span className="name">
                      {h.favorite && (
                        <span className="rowstar" title="已加星标">
                          ★
                        </span>
                      )}
                      {h.status !== "ok" && <span className="dot">! </span>}
                      {h.name}
                    </span>
                    <span className="ver">{h.version ?? ""}</span>
                    <span className={`kind k-${h.kind}`}>{h.kind}</span>
                  </div>
                );
              })}
            </div>
          )}
        </div>

        <div className="detail">
          {importOpen ? (
            <ImportPanel
              droppedPath={droppedPath}
              onDropConsumed={() => setDroppedPath(null)}
              onClose={() => setImportOpen(false)}
              notify={setNotice}
              onDataChanged={() => {
                setReloadKey((k) => k + 1);
                void refreshEnv();
              }}
              onImported={(t) => {
                // 导入即 confirmed：把视图切回去并选中它，否则"导完看不见"
                setView("confirmed");
                setKindFilter(null);
                setQuery("");
                setReloadKey((k) => k + 1);
                setSelected(t.id);
                void refreshEnv();
              }}
            />
          ) : !detail ? (
            <div className="empty">
              <span className="glyph">▤</span>
              选择左侧条目查看详情
            </div>
          ) : (
            <>
              <div className="detail-head">
                {detail.id != null ? (
                  <RowIcon id={detail.id} kind={detail.kind} />
                ) : (
                  <span className={`badge b-${detail.kind}`}>
                    {KIND_LABEL[detail.kind].slice(0, 1)}
                  </span>
                )}
                <div className="detail-title">
                  <h2>{detail.name}</h2>
                  <div className="sub mono">{detail.path ?? "（无本地路径）"}</div>
                </div>
                <button
                  className={`starbtn ${detail.favorite ? "on" : ""}`}
                  onClick={() => void doFavorite()}
                  title={detail.favorite ? "取消星标（快捷键 s）" : "加星标（快捷键 s）"}
                  aria-pressed={detail.favorite}
                >
                  {detail.favorite ? "★" : "☆"}
                </button>
                <span className="kind">{detail.kind}</span>
              </div>

              <div className="tabs">
                {(["info", "config", "docs", "ai"] as const).map((t) => (
                  <div
                    key={t}
                    className={`tab ${detailTab === t ? "active" : ""}`}
                    onClick={() => setDetailTab(t)}
                    title={
                      t === "config"
                        ? "登记配置文件、拍快照、看 diff、还原"
                        : t === "docs"
                          ? "README/手册索引与正文预览"
                          : t === "ai"
                            ? "AI 描述建议与文档问答"
                            : undefined
                    }
                  >
                    {t === "info" ? "详情" : t === "config" ? "配置" : t === "docs" ? "文档" : "AI"}
                  </div>
                ))}
              </div>

              {detailTab === "info" && (
                <>
                  <dl className="kv">
                    <dt>类型</dt>
                    <dd>
                      {KIND_LABEL[detail.kind]}（{detail.kind}）
                    </dd>
                    <dt>版本</dt>
                    <dd>
                      {detail.version ?? "–"}
                      {detail.version_src ? ` · 来源 ${detail.version_src}` : ""}
                    </dd>
                    <dt>架构</dt>
                    <dd>
                      {detail.arch ?? "–"} / {detail.subsystem ?? "–"}
                    </dd>
                    <dt>厂商</dt>
                    <dd>{detail.vendor ?? "–"}</dd>
                    <dt>描述</dt>
                    <dd>
                      {detail.desc_short ?? "–"}
                      {detail.desc_src ? ` · 来源 ${detail.desc_src}` : ""}
                    </dd>
                    <dt>来源</dt>
                    <dd>{detail.source ?? "–"}</dd>
                    <dt>确认状态</dt>
                    <dd>{detail.review_state}</dd>
                    <dt>尺寸</dt>
                    <dd>{detail.size_bytes ? humanBytes(detail.size_bytes) : "–"}</dd>
                    <dt>指纹</dt>
                    <dd className="mono">{detail.head_hash ?? "–"}</dd>
                  </dl>

                  {launchInfo && <div className="cmd">{launchInfo.command_line}</div>}

                  <div className="actions">
                    <button onClick={() => void doLaunch(false)}>只看命令</button>
                    <button className="primary" onClick={() => void doLaunch(true)}>
                      执行
                    </button>
                    {detail.review_state === "pending" && (
                      <>
                        <button onClick={() => void doReview("accept")}>确认入库</button>
                        <button onClick={() => void doReview("reject")}>丢弃</button>
                      </>
                    )}
                    {detail.review_state === "rejected" && (
                      <button onClick={() => void doReview("pending")}>恢复为待确认</button>
                    )}
                  </div>
                  <div className="hint">
                    Enter 预览命令 · Ctrl+Enter 直接执行 · s 切星标 · 双击列表项执行
                    <br />
                    执行前这里会显示完整命令行，你不会被“点一下就跑了什么”。
                  </div>
                </>
              )}

              {detailTab === "config" && detail.id != null && <ConfigTab toolId={detail.id} />}

              {detailTab === "docs" && detail.id != null && (
                <DocTab toolId={detail.id} focusDocId={focusDocId} />
              )}

              {detailTab === "ai" && detail.id != null && (
                <AiTab
                  toolId={detail.id}
                  toolName={detail.name}
                  currentDesc={detail.desc_short}
                  onOpenDoc={(docId) => {
                    setFocusDocId(docId);
                    setDetailTab("docs");
                  }}
                  onApplied={() => {
                    if (selected != null) void api.detail(selected).then(setDetail);
                    setReloadKey((k) => k + 1);
                  }}
                />
              )}
            </>
          )}
        </div>
      </div>


      <div className="statusbar">
        <div className={`status-msg ${notice ? "warn" : ""}`} title={statusLine}>
          <span className="status-dot" />
          <span className="status-text">{statusLine}</span>
        </div>
        {env && (
          <div className="status-meta">
            <span className="si" title={`数据目录：${env.data_dir}`}>
              <span className="si-k">数据</span>
              <span className="mono">{shortPath(env.data_dir)}</span>
            </span>
            <span className="si" title={`判定原因：${env.reason}`}>
              <span className="si-k">模式</span>
              <span className="si-v">{env.mode}</span>
            </span>
            <span className="si" title="已缓存的图标文件数">
              <span className="si-k">图标</span>
              <span className="si-v">{env.icons}</span>
            </span>
            {eventsReady !== null && (
              <span
                className={`si ${eventsReady ? "ok" : "bad"}`}
                title={eventsReady ? "进度事件通道正常" : "事件通道被拒：检查 capabilities"}
              >
                <i className="dot" />
                <span className="si-v">{eventsReady ? "事件正常" : "事件断开"}</span>
              </span>
            )}
            {env.warnings.length > 0 && (
              <span className="si bad" title={env.warnings.join("\n")}>
                <i className="dot" />
                <span className="si-v">告警 {env.warnings.length}</span>
              </span>
            )}
          </div>
        )}
      </div>
    </div>
  );
}
