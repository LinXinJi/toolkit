import { useCallback, useEffect, useState } from "react";
import { api, humanBytes, type DocSummary, type DocText } from "./api";

/** 工具详情里的"文档"页签：列文档 + 预览正文 + 建立索引 */
export default function DocTab({
  toolId,
  focusDocId,
}: {
  toolId: number;
  focusDocId: number | null;
}) {
  const [docs, setDocs] = useState<DocSummary[]>([]);
  const [active, setActive] = useState<number | null>(null);
  const [preview, setPreview] = useState<DocText | null>(null);
  const [notice, setNotice] = useState("");
  const [busy, setBusy] = useState(false);
  /** 手动登记一篇文档（自动发现覆盖不到的手册/笔记） */
  const [addPath, setAddPath] = useState("");

  const reload = useCallback(async () => {
    try {
      const list = await api.toolDocs(toolId);
      setDocs(list);
      return list;
    } catch (e) {
      setNotice(`读取文档失败：${String(e)}`);
      return [];
    }
  }, [toolId]);

  useEffect(() => {
    void reload().then((list) => {
      const want = focusDocId ?? list[0]?.id ?? null;
      setActive(want);
    });
    // focusDocId 变化时（从 AI 引用点进来）重新选中文档
  }, [reload, focusDocId]);

  useEffect(() => {
    if (active == null) {
      setPreview(null);
      return;
    }
    let cancelled = false;
    void api
      .docText(active)
      .then((t) => {
        if (!cancelled) setPreview(t);
      })
      .catch((e) => setNotice(`读取正文失败：${String(e)}`));
    return () => {
      cancelled = true;
    };
  }, [active]);

  const index = async () => {
    setBusy(true);
    setNotice("");
    try {
      const msg = await api.docIndexTool(toolId);
      setNotice(msg);
      const list = await reload();
      setActive(list[0]?.id ?? null);
    } catch (e) {
      setNotice(`建立索引失败：${String(e)}`);
    } finally {
      setBusy(false);
    }
  };

  const addDoc = async () => {
    const p = addPath.trim();
    if (!p) return;
    setBusy(true);
    setNotice("");
    try {
      const msg = await api.docAdd(toolId, p, null);
      setNotice(msg);
      setAddPath("");
      const list = await reload();
      setActive(list[0]?.id ?? null);
    } catch (e) {
      setNotice(`添加失败：${String(e)}`);
    } finally {
      setBusy(false);
    }
  };

  const current = docs.find((d) => d.id === active) ?? null;

  return (
    <div className="tabbody">
      <div className="tabbar">
        <span className="grow">
          {docs.length > 0 ? `${docs.length} 篇文档` : "未索引"}
        </span>
        {docs.length > 0 && (
          <button onClick={() => void index()} disabled={busy}>
            {busy ? "索引中…" : "重新索引"}
          </button>
        )}
        {current && (
          <button
            onClick={() => {
              void api.docOpen(current.id).catch((e) => setNotice(String(e)));
            }}
          >
            用系统程序打开
          </button>
        )}
      </div>
      {notice && <div className="tabnotice">{notice}</div>}

      <div className="docadd">
        <input
          className="mono"
          placeholder="手动添加文档：D:\手册\piik.md 或 %USERPROFILE%\Documents\notes.txt（pdf/chm 只登记）"
          value={addPath}
          onChange={(e) => setAddPath(e.target.value)}
          onKeyDown={(e) => {
            if (e.key === "Enter") void addDoc();
          }}
        />
        <button onClick={() => void addDoc()} disabled={busy || !addPath.trim()}>
          添加
        </button>
      </div>

      {docs.length === 0 ? (
        <div className="docempty">
          <span className="glyph">▤</span>
          <h3>这个工具还没有文档</h3>
          <p>「建立索引」会做两件事，都是只读的（除了抓 --help）：</p>
          <ul>
            <li>
              在程序所在目录（含一层 <code>docs/</code>）里找 README、CHANGELOG、手册
            </li>
            <li>
              运行一次 <code>&lt;程序&gt; --help</code>，抓帮助文本（3 秒超时即结束进程）
            </li>
          </ul>
          <button className="primary" onClick={() => void index()} disabled={busy}>
            {busy ? "索引中…" : "建立索引"}
          </button>
          <div className="note">
            PDF / CHM 只登记路径、不抽正文；索引后的正文参与「问文档」与全文检索。
          </div>
        </div>
      ) : (
        <>
          <div className="doclist">
            {docs.map((d) => (
              <div
                key={d.id}
                className={`docrow ${active === d.id ? "sel" : ""}`}
                onClick={() => setActive(d.id)}
              >
                <span className="dtitle">{d.title}</span>
                <span className="dkind">{d.kind}</span>
                <span className={`dtext ${d.has_text ? "ok" : ""}`}>
                  {d.has_text ? "可检索" : "仅登记"}
                </span>
                <span className="dsize">{humanBytes(d.bytes)}</span>
              </div>
            ))}
          </div>
          <div className="docpreview">
            {preview?.has_text ? (
              <>
                <pre className="mono">{preview.text}</pre>
                {preview.truncated && (
                  <div className="tabnotice">
                    只显示前 400 行（共 {preview.total_lines} 行）。看全文请用「用系统程序打开」。
                  </div>
                )}
              </>
            ) : (
              <div className="empty">
                {preview
                  ? "这类文档没有抽取正文（PDF/CHM），用「用系统程序打开」看。"
                  : "选择上方文档查看内容"}
              </div>
            )}
          </div>
        </>
      )}
    </div>
  );
}
