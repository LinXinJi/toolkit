import { useEffect, useState } from "react";
import {
  api,
  type AiState,
  type AskReply,
  type DescribeReply,
} from "./api";

/** 工具详情里的"AI"页签：描述建议 + 文档问答。所有结果都要人点「采用」才生效。 */
export default function AiTab({
  toolId,
  toolName,
  currentDesc,
  onOpenDoc,
  onApplied,
}: {
  toolId: number;
  toolName: string;
  currentDesc: string | null;
  onOpenDoc: (docId: number) => void;
  onApplied: () => void;
}) {
  const [st, setSt] = useState<AiState | null>(null);
  const [draft, setDraft] = useState<DescribeReply | null>(null);
  /** 草稿的两段文本：允许采纳前手改（AI 只是建议） */
  const [editShort, setEditShort] = useState("");
  const [editLong, setEditLong] = useState("");
  const [question, setQuestion] = useState("");
  const [answer, setAnswer] = useState<AskReply | null>(null);
  const [busy, setBusy] = useState("");
  const [notice, setNotice] = useState("");

  useEffect(() => {
    void api.aiState().then(setSt).catch(() => setSt(null));
    setDraft(null);
    setAnswer(null);
    setNotice("");
  }, [toolId]);

  const genDesc = async (refresh = false) => {
    setBusy("desc");
    setNotice("");
    try {
      const d = await api.aiDescribe(toolId, refresh);
      setDraft(d);
      setEditShort(d.desc);
      setEditLong(d.desc_long ?? "");
    } catch (e) {
      setNotice(`生成失败：${String(e)}`);
    } finally {
      setBusy("");
    }
  };

  const applyDesc = async () => {
    if (!draft) return;
    setBusy("apply");
    try {
      await api.aiApplyDescription(
        toolId,
        editShort.trim(),
        editLong.trim() || null,
        draft.tags,
      );
      setNotice(
        editLong.trim()
          ? "已写入一句话描述 + 详细描述（desc_src=ai）"
          : "已写入描述（desc_src=ai），不满意可以再生成或手改",
      );
      setDraft(null);
      onApplied();
    } catch (e) {
      setNotice(`写入失败：${String(e)}`);
    } finally {
      setBusy("");
    }
  };

  /** 先建文档索引（会抓一次 --help），再重新生成——补证据最快的一步 */
  const indexThenGen = async () => {
    setBusy("index");
    setNotice("");
    try {
      const msg = await api.docIndexTool(toolId);
      setNotice(`${msg}；正在用新证据重新生成…`);
      await genDesc(true);
    } catch (e) {
      setNotice(`建索引失败：${String(e)}`);
    } finally {
      setBusy("");
    }
  };

  const ask = async () => {
    const q = question.trim();
    if (!q) return;
    setBusy("ask");
    setNotice("");
    setAnswer(null);
    try {
      setAnswer(await api.aiAsk(q, 3));
    } catch (e) {
      setNotice(`提问失败：${String(e)}`);
    } finally {
      setBusy("");
    }
  };

  return (
    <div className="tabbody">
      <div className="tabbar">
        <span className="grow">
          {st ? `${st.model} · 今日 ${st.tokens_today}/${st.daily_budget} token` : "AI 状态未知"}
          {st && !st.configured && " · 未配置"}
        </span>
        {st && st.cache_entries > 0 && <span className="muted">缓存 {st.cache_entries}</span>}
      </div>

      {st && !st.configured && (
        <div className="tabnotice warn">
          未配置 API Key。在终端运行一次：
          <br />
          <span className="mono">toolkit ai config --key &lt;你的 DeepSeek Key&gt;</span>
        </div>
      )}
      {notice && <div className="tabnotice">{notice}</div>}

      {/* ① 描述建议 */}
      <div className="aiblock">
        <div className="aihead">描述建议</div>
        <div className="muted">
          当前描述：{currentDesc ?? "（无）"}
        </div>
        <div className="actions">
          <button onClick={() => void genDesc(false)} disabled={!!busy || !st?.configured}>
            {busy === "desc" ? "生成中…" : draft ? "重新生成" : "AI 生成描述"}
          </button>
          {draft && (
            <>
              <button
                onClick={() => void genDesc(true)}
                disabled={!!busy || !st?.configured}
                title="跳过缓存再问一次——同一输入命中缓存会返回一模一样的文本"
              >
                跳过缓存再生成
              </button>
              <button
                onClick={() => void indexThenGen()}
                disabled={!!busy || !st?.configured}
                title="先建文档索引（会抓一次 --help），再用新证据重新生成"
              >
                {busy === "index" ? "建索引中…" : "先建文档索引再生成"}
              </button>
            </>
          )}
        </div>
        <div className="muted">
          提示：先在「文档」页签建索引（README / --help），模型才有真材料，描述会准得多。
        </div>
        {draft && (
          <div className="draft">
            {draft.degraded && (
              <div className="tabnotice warn">
                模型输出不是 JSON，已降级成首行文本。可以重试一次，或直接手改。
              </div>
            )}
            <label className="draftfield">
              <span>
                一句话描述 <b>{editShort.trim().length}</b> 字
              </span>
              <textarea
                rows={2}
                value={editShort}
                onChange={(e) => setEditShort(e.target.value)}
                placeholder="40~80 字，说清用途和典型场景"
              />
            </label>
            <label className="draftfield">
              <span>
                详细描述 <b>{editLong.trim().length}</b> 字
              </span>
              <textarea
                rows={4}
                value={editLong}
                onChange={(e) => setEditLong(e.target.value)}
                placeholder="2~4 句，写功能点、常见用法、注意事项（可留空）"
              />
            </label>
            {draft.basis && (
              <div className="muted">
                依据：{draft.basis}
              </div>
            )}
            <div className="draftmeta">
              {draft.tags.map((t) => (
                <span key={t} className="cfgtag">
                  {t}
                </span>
              ))}
              {draft.category && <span className="cfgtag">{draft.category}</span>}
              {!draft.tags.length && !draft.category && <span className="muted">无标签/分类</span>}
            </div>
            <div className="actions">
              <button
                className="primary"
                onClick={() => void applyDesc()}
                disabled={busy === "apply" || !editShort.trim()}
              >
                {busy === "apply" ? "写入中…" : "采用"}
              </button>
              <button onClick={() => setDraft(null)}>丢弃</button>
              <span className="hint" style={{ marginTop: 0 }}>
                两段都会写入（空着就不写）；改动只在你点「采用」后生效
              </span>
            </div>
          </div>
        )}
      </div>

      {/* ② 文档问答 */}
      <div className="aiblock">
        <div className="aihead">问文档</div>
        <div className="muted">基于本地文档索引回答（先「文档」页签建立索引）</div>
        <textarea
          className="askbox"
          placeholder={`例如：${toolName} 怎么批量解压？`}
          value={question}
          onChange={(e) => setQuestion(e.target.value)}
          rows={2}
        />
        <div className="actions">
          <button onClick={() => void ask()} disabled={!!busy || !question.trim() || !st?.configured}>
            {busy === "ask" ? "思考中…" : "提问"}
          </button>
        </div>
        {answer && (
          <div className="answer">
            <div className="atext">{answer.text}</div>
            {answer.citations.length > 0 && (
              <div className="cites">
                {answer.citations.map((c) => (
                  <button key={c.doc_id} className="cite" onClick={() => onOpenDoc(c.doc_id)}>
                    [{c.doc_id}] {c.tool_name} · {c.title}
                  </button>
                ))}
              </div>
            )}
            {answer.cached && <div className="muted">命中本地缓存，未产生费用</div>}
          </div>
        )}
      </div>
    </div>
  );
}
