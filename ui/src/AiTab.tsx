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

  const genDesc = async () => {
    setBusy("desc");
    setNotice("");
    try {
      setDraft(await api.aiDescribe(toolId));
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
      await api.aiApplyDescription(toolId, draft.desc);
      setNotice("已写入描述（desc_src=ai），不满意可以再生成或手改");
      setDraft(null);
      onApplied();
    } catch (e) {
      setNotice(`写入失败：${String(e)}`);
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
          <button onClick={() => void genDesc()} disabled={!!busy || !st?.configured}>
            {busy === "desc" ? "生成中…" : "AI 生成描述"}
          </button>
        </div>
        {draft && (
          <div className="draft">
            <div className="dtext">
              {draft.desc}
              {draft.degraded && <span className="muted">（模型输出非 JSON，已降级）</span>}
            </div>
            <div className="muted">
              标签：{draft.tags.length ? draft.tags.join(", ") : "-"} · 分类：
              {draft.category ?? "-"}
            </div>
            <div className="actions">
              <button className="primary" onClick={() => void applyDesc()} disabled={busy === "apply"}>
                采用
              </button>
              <button onClick={() => setDraft(null)}>丢弃</button>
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
