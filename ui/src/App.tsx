import { useCallback, useEffect, useMemo, useRef, useState } from "react";
import { useVirtualizer } from "@tanstack/react-virtual";
import {
  api,
  humanBytes,
  type EnvInfo,
  type Kind,
  type LaunchReport,
  type Tool,
  type ToolSummary,
} from "./api";

type Filter = { kind: "all" | "pending" | "fav" } | { kind: "type"; value: Kind };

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

export default function App() {
  const [env, setEnv] = useState<EnvInfo | null>(null);
  const [query, setQuery] = useState("");
  const [filter, setFilter] = useState<Filter>({ kind: "all" });
  const [hits, setHits] = useState<ToolSummary[]>([]);
  const [selected, setSelected] = useState<number | null>(null);
  const [detail, setDetail] = useState<Tool | null>(null);
  const [notice, setNotice] = useState<string>("");
  const [busy, setBusy] = useState<string>("");
  const [launchInfo, setLaunchInfo] = useState<LaunchReport | null>(null);

  const searchRef = useRef<HTMLInputElement>(null);
  const listRef = useRef<HTMLDivElement>(null);

  const refreshEnv = useCallback(async () => {
    try {
      setEnv(await api.envInfo());
    } catch (e) {
      setNotice(`读取环境失败：${String(e)}`);
    }
  }, []);

  // 初次加载
  useEffect(() => {
    void refreshEnv();
  }, [refreshEnv]);

  // 检索（带 120ms 防抖，避免每敲一个字都打一次库）
  useEffect(() => {
    let cancelled = false;
    const timer = window.setTimeout(async () => {
      try {
        let data: ToolSummary[];
        if (filter.kind === "pending") {
          data = await api.pending(500);
        } else {
          let q = query;
          if (filter.kind === "fav") q = `${q} fav:1`.trim();
          if (filter.kind === "type") q = `${q} kind:${filter.value}`.trim();
          data = await api.search(q, 500, 0);
        }
        if (!cancelled) {
          setHits(data);
          setSelected((prev) => {
            if (prev && data.some((h) => h.id === prev)) return prev;
            return data.length > 0 ? data[0].id : null;
          });
        }
      } catch (e) {
        if (!cancelled) setNotice(`检索失败：${String(e)}`);
      }
    }, 120);
    return () => {
      cancelled = true;
      window.clearTimeout(timer);
    };
  }, [query, filter]);

  // 选中项详情
  useEffect(() => {
    if (selected == null) {
      setDetail(null);
      return;
    }
    let cancelled = false;
    setLaunchInfo(null);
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
      if (hits.length === 0) return;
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

  const doReview = useCallback(
    async (action: "accept" | "reject") => {
      if (!detail?.id) return;
      try {
        await api.review([detail.id], action);
        setNotice(action === "accept" ? "已确认，进入正式库" : "已拒绝（墓碑，不会再冒出来）");
        // 列表会变：重新拉一次
        setFilter((f) => ({ ...f }));
        setSelected(null);
        void refreshEnv();
      } catch (e) {
        setNotice(`审核失败：${String(e)}`);
      }
    },
    [detail, refreshEnv],
  );

  const doDiscover = useCallback(
    async (which: "registry" | "startmenu" | "apps" | "all") => {
      setBusy("正在发现…（首次会慢，之后走缓存）");
      try {
        const rep = await api.discover(
          which === "all" || which === "registry",
          which === "all" || which === "startmenu",
          which === "all" || which === "apps",
          false,
          false,
        );
        const parts = [rep.registry, rep.start_menu, rep.apps].filter(Boolean).join("； ");
        setNotice(`发现完成：新增草稿 ${rep.added} 条（待确认共 ${rep.pending_total}）。${parts}`);
        void refreshEnv();
      } catch (e) {
        setNotice(`发现失败：${String(e)}`);
      } finally {
        setBusy("");
      }
    },
    [refreshEnv],
  );

  // 快捷键：Ctrl+K 聚焦搜索，↑↓ 选择，Enter 预览命令，Ctrl+Enter 执行
  useEffect(() => {
    const onKey = (e: KeyboardEvent) => {
      if (e.ctrlKey && e.key.toLowerCase() === "k") {
        e.preventDefault();
        searchRef.current?.focus();
        searchRef.current?.select();
        return;
      }
      if (document.activeElement === searchRef.current) {
        if (e.key === "ArrowDown") {
          e.preventDefault();
          move(1);
        } else if (e.key === "ArrowUp") {
          e.preventDefault();
          move(-1);
        } else if (e.key === "Enter") {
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
      } else if (e.key === "/") {
        e.preventDefault();
        searchRef.current?.focus();
      }
    };
    window.addEventListener("keydown", onKey);
    return () => window.removeEventListener("keydown", onKey);
  }, [move, doLaunch, detail]);

  const virtualizer = useVirtualizer({
    count: hits.length,
    getScrollElement: () => listRef.current,
    estimateSize: () => 30,
    overscan: 12,
  });

  const facets = useMemo(() => {
    const counts = new Map<Kind, number>();
    for (const h of hits) counts.set(h.kind, (counts.get(h.kind) ?? 0) + 1);
    return KIND_ORDER.filter((k) => counts.has(k)).map((k) => ({ k, n: counts.get(k)! }));
  }, [hits]);

  const statusLine = notice || (busy ? busy : "Ctrl+K 搜索 · ↑↓ 选择 · Enter 预览命令 · Ctrl+Enter 执行");

  return (
    <div className="app">
      <div className="topbar">
        <input
          ref={searchRef}
          className="search"
          placeholder="搜索工具（支持 kind:cli、tag:dev、fav:1）…  Ctrl+K"
          value={query}
          onChange={(e) => setQuery(e.target.value)}
        />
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
        <button
          onClick={() => {
            setFilter({ kind: "pending" });
            setQuery("");
          }}
        >
          审核队列
        </button>
        <button onClick={() => void doDiscover("all")} disabled={!!busy}>
          发现已装软件
        </button>
      </div>

      <div className="main">
        <div className="facets">
          <div className="facet-title">视图</div>
          <div
            className={`facet ${filter.kind === "all" ? "active" : ""}`}
            onClick={() => setFilter({ kind: "all" })}
          >
            <span>全部</span>
            <span className="n">{filter.kind === "all" ? hits.length : ""}</span>
          </div>
          <div
            className={`facet ${filter.kind === "pending" ? "active" : ""}`}
            onClick={() => setFilter({ kind: "pending" })}
          >
            <span>待确认</span>
            <span className="n">{env?.counts.pending ?? ""}</span>
          </div>
          <div
            className={`facet ${filter.kind === "fav" ? "active" : ""}`}
            onClick={() => setFilter({ kind: "fav" })}
          >
            <span>星标</span>
          </div>
          <div className="facet-title">按类型</div>
          {facets.map(({ k, n }) => (
            <div
              key={k}
              className={`facet ${filter.kind === "type" && filter.value === k ? "active" : ""}`}
              onClick={() => setFilter({ kind: "type", value: k })}
            >
              <span>{KIND_LABEL[k]}</span>
              <span className="n">{n}</span>
            </div>
          ))}
        </div>

        <div className="list" ref={listRef}>
          {hits.length === 0 ? (
            <div className="empty">
              没有匹配的工具。
              <br />
              点右上角「发现已装软件」，或用 <span className="mono">Ctrl+K</span> 换个词。
            </div>
          ) : (
            <div style={{ height: virtualizer.getTotalSize(), position: "relative" }}>
              {virtualizer.getVirtualItems().map((vi) => {
                const h = hits[vi.index];
                const isPending = filter.kind === "pending";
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
                    <span className="name">
                      {isPending && <span className="dot confirmed">● </span>}
                      {h.status !== "ok" && <span className="dot">! </span>}
                      {h.name}
                    </span>
                    <span className="ver">{h.version ?? ""}</span>
                    <span className="kind">{h.kind}</span>
                  </div>
                );
              })}
            </div>
          )}
        </div>

        <div className="detail">
          {!detail ? (
            <div className="empty">选择左侧条目查看详情</div>
          ) : (
            <>
              <h2>{detail.name}</h2>
              <div className="sub mono">{detail.path ?? "（无本地路径）"}</div>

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
                <dd>{detail.desc_short ?? "–"}</dd>
                <dt>来源</dt>
                <dd>{detail.source ?? "–"}</dd>
                <dt>确认状态</dt>
                <dd>{detail.review_state}</dd>
                <dt>尺寸</dt>
                <dd>{detail.size_bytes ? humanBytes(detail.size_bytes) : "–"}</dd>
                <dt>指纹</dt>
                <dd className="mono">{detail.head_hash ?? "–"}</dd>
              </dl>

              {launchInfo && (
                <div className="cmd">{launchInfo.command_line}</div>
              )}

              <div className="actions">
                <button onClick={() => void doLaunch(false)}>只看命令</button>
                <button className="primary" onClick={() => void doLaunch(false)}>
                  （同上）执行
                </button>
                {detail.review_state === "pending" && (
                  <>
                    <button onClick={() => void doReview("accept")}>确认入库</button>
                    <button onClick={() => void doReview("reject")}>拒绝</button>
                  </>
                )}
              </div>
              <div className="hint">
                Enter 预览命令 · Ctrl+Enter 直接执行 · 双击列表项执行
                <br />
                执行前这里会显示完整命令行，你不会被"点一下就跑了什么"。
              </div>
            </>
          )}
        </div>
      </div>

      <div className="statusbar">
        <span className={notice ? "warn" : ""}>{statusLine}</span>
        {env && (
          <>
            <span>
              数据目录 <span className="mono">{env.data_dir}</span>
            </span>
            <span>
              模式 {env.mode}（{env.reason}）
            </span>
            {env.warnings.length > 0 && <span className="err">告警 {env.warnings.length}</span>}
          </>
        )}
      </div>
    </div>
  );
}
