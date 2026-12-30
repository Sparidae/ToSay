import {
  ArrowDown, ArrowUp, Copy, FileText, ListOrdered, Loader2, Mic,
  Pause, Pencil, RotateCcw, Send, Sparkles, Trash2,
} from "lucide-react";
import { useEffect, useRef, useState } from "react";
import { api } from "../lib/api";
import type { DictationDraft, DraftAction } from "../types/tosay";

interface ComposePageProps {
  draft: DictationDraft;
  onAction: (action: DraftAction) => Promise<void>;
  onNotify: (kind: "success" | "info" | "error", message: string) => void;
  hotkey: string;
}

const button = "inline-flex items-center justify-center gap-1.5 rounded-md px-3 py-1.5 text-[13px] font-medium whitespace-nowrap transition-colors focus-visible:outline-notion-blue disabled:opacity-40 disabled:cursor-not-allowed ";
const primary = button + "bg-notion-blue text-white enabled:hover:bg-[#1B6EC2]";
const secondary = button + "border border-notion-border bg-white enabled:hover:bg-notion-sidebar";
const tool = "rounded p-1 text-notion-muted enabled:hover:bg-notion-hover enabled:hover:text-notion-ink focus-visible:outline-notion-blue disabled:opacity-30";
const pane = "flex min-h-0 min-w-0 flex-col overflow-hidden rounded-lg border border-notion-border";
const toolbar = "flex min-h-[44px] shrink-0 items-center justify-between gap-2 border-b border-notion-border bg-notion-sidebar px-3";
const footer = "flex shrink-0 flex-wrap items-center justify-end gap-2 border-t border-notion-border p-3";

export function ComposePage({ draft, onAction, onNotify, hotkey }: ComposePageProps) {
  const { active, busy, armed, segments, result, error } = draft;
  const [pending, setPending] = useState(false);
  const [manual, setManual] = useState<string | null>(null);
  const [prompt, setPrompt] = useState<DraftAction | null>(null);
  const dialog = useRef<HTMLDialogElement>(null);
  const list = useRef<HTMLOListElement>(null);
  const hasPrompt = prompt !== null;
  const text = manual ?? result;
  const dirty = manual !== null && manual !== result;
  const locked = pending || busy || armed;
  const canSend = !locked && !active && !!text.trim();

  useEffect(() => {
    setManual(null);
  }, [result]);

  useEffect(() => {
    if (active) list.current?.lastElementChild?.scrollIntoView({ block: "nearest" });
  }, [active, segments.length]);

  useEffect(() => {
    if (hasPrompt) dialog.current?.showModal();
  }, [hasPrompt]);

  async function run(action: DraftAction) {
    setPending(true);
    try {
      await onAction(action);
      dialog.current?.close();
      setManual(null);
    } catch {
      // App reports the error. Keep the editor open for another attempt.
    } finally {
      setPending(false);
    }
  }

  function request(action: DraftAction) {
    if (action.type === "clear" || action.type === "edit" || action.type === "remove" ||
        (result && !(action.type === "collect" && !action.enabled))) {
      setPrompt(action);
    } else {
      void run(action);
    }
  }

  async function copy() {
    try {
      await api.copyText(text);
      onNotify("success", "已复制合稿");
    } catch (err) {
      onNotify("error", "复制失败：" + String(err));
    }
  }

  return (
    <div
      className="flex h-[calc(100vh-4rem)] min-h-[420px] flex-col gap-4"
      onBlur={(event) => {
        if (dirty && text.trim() && !pending && !event.currentTarget.contains(event.relatedTarget)) {
          void run({ type: "save_result", text });
        }
      }}
    >
      <header className="flex items-center justify-between gap-3">
        <div className="min-w-0">
          <h1 className="text-[24px] font-semibold tracking-[-0.02em] leading-tight">多段合稿</h1>
          <p className="mt-1 text-[13px] text-notion-muted" role="status">
            {armed ? (
              <>切到目标输入框，按 <kbd className="text-notion-ink">Ctrl+Alt+Enter</kbd> 上屏一次，Esc 取消。</>
            ) : active ? (
              <span className="text-notion-green">正在收集 · 按 {hotkey} 分段口述，暂不上屏。</span>
            ) : segments.length ? "收集已暂停，确认合稿后可一次上屏。" : (
              <>开始收集后，用 {hotkey} 分段口述，确认后一次上屏。</>
            )}
          </p>
        </div>
        {armed ? (
          <button className={secondary} disabled={pending} onClick={() => void run({ type: "cancel" })}>
            取消准备
          </button>
        ) : (
          <button
            className={active || segments.length ? secondary : primary}
            disabled={locked || dirty}
            onClick={() => request({ type: "collect", enabled: !active })}
          >
            {active ? <Pause size={15} /> : <Mic size={15} />}
            {active ? "暂停收集" : segments.length ? "继续收集" : "开始收集"}
          </button>
        )}
      </header>

      {error && (
        <p role="alert" className="max-h-20 overflow-y-auto break-words rounded-md bg-[#FFF4F3] px-3 py-2 text-[13px] text-[#B83232]">
          {error}
        </p>
      )}

      <div className="grid min-h-0 flex-1 grid-cols-2 grid-rows-1 gap-4">
        <section aria-label="口述片段" className={pane}>
          <div className={toolbar}>
            <h2 className="font-semibold">口述片段 <span className="ml-1 text-[12px] font-normal tabular-nums text-notion-muted">{segments.length}</span></h2>
            {segments.length > 0 && (
              <button
                className="rounded px-2 py-1 text-[12px] text-notion-muted enabled:hover:bg-[#FCEAEA] enabled:hover:text-notion-red disabled:opacity-40"
                disabled={locked || dirty}
                onClick={() => request({ type: "clear" })}
              >清空</button>
            )}
          </div>
          {segments.length === 0 ? (
            <div className="flex flex-1 flex-col items-center justify-center gap-2 text-[13px] text-notion-muted">
              <ListOrdered size={24} strokeWidth={1.5} />
              {active ? "等待第一段口述" : "还没有口述片段"}
            </div>
          ) : (
            <ol ref={list} className="min-h-0 flex-1 divide-y divide-notion-border overflow-y-auto px-3">
              {segments.map(({ id, text, raw_text }, index) => (
                <li key={id} className="py-3">
                  <div className="mb-1 flex items-center gap-1">
                    <span className="mr-auto text-[12px] tabular-nums text-notion-muted">第 {index + 1} 段</span>
                    <button className={tool} disabled={locked || dirty} title="编辑片段" aria-label="编辑片段"
                      onClick={() => request({ type: "edit", id, text })}><Pencil size={14} /></button>
                    <button className={tool} disabled={locked || dirty || !index} title="上移" aria-label="上移"
                      onClick={() => request({ type: "move", id, offset: -1 })}><ArrowUp size={15} /></button>
                    <button className={tool} disabled={locked || dirty || index === segments.length - 1} title="下移" aria-label="下移"
                      onClick={() => request({ type: "move", id, offset: 1 })}><ArrowDown size={15} /></button>
                    <button className={tool} disabled={locked || dirty} title="删除片段" aria-label="删除片段"
                      onClick={() => request({ type: "remove", id })}><Trash2 size={14} /></button>
                  </div>
                  <p className="whitespace-pre-wrap break-words leading-relaxed">{text}</p>
                  {raw_text !== text && (
                    <details className="mt-2 text-[12px] text-notion-muted">
                      <summary className="cursor-pointer hover:text-notion-ink">查看原文</summary>
                      <p className="my-1 whitespace-pre-wrap break-words">{raw_text}</p>
                      <button className="inline-flex items-center gap-1 text-notion-blue disabled:opacity-40" disabled={locked || dirty}
                        onClick={() => request({ type: "edit", id, text: raw_text })}>
                        <RotateCcw size={12} />恢复原文
                      </button>
                    </details>
                  )}
                </li>
              ))}
            </ol>
          )}
          <div className={footer}>
            <button className={secondary} disabled={locked || dirty || !segments.length}
              onClick={() => request({ type: "join" })}>按序拼接</button>
            {busy ? (
              <button className={secondary} disabled={pending} onClick={() => void run({ type: "cancel" })}>
                取消生成
              </button>
            ) : (
              <button className={result ? secondary : primary} disabled={locked || dirty || segments.length < 2}
                title={segments.length < 2 ? "至少需要两段口述" : "按最后的意思整理片段"} onClick={() => request({ type: "compose" })}>
                <Sparkles size={15} />智能合稿
              </button>
            )}
          </div>
        </section>

        <section aria-label="合稿预览" aria-busy={busy} className={pane}>
          <div className={toolbar}>
            <h2 className="font-semibold">合稿预览</h2>
            {dirty ? (
              <div className="flex items-center gap-2 text-[12px]">
                <button className="text-notion-muted hover:text-notion-ink" disabled={pending} onClick={() => setManual(null)}>撤销修改</button>
                <button className="font-medium text-notion-blue disabled:opacity-40" disabled={locked || !text.trim()}
                  onClick={() => void run({ type: "save_result", text })}>保存修改</button>
              </div>
            ) : (
              <span className="text-[12px] text-notion-muted">{armed ? "已准备上屏" : result && !busy && !active ? "可直接编辑" : ""}</span>
            )}
          </div>
          {busy || !result ? (
            <div role="status" className="flex flex-1 flex-col items-center justify-center gap-2 text-[13px] text-notion-muted">
              {busy ? <Loader2 size={22} className="animate-spin text-notion-blue" /> : <FileText size={24} strokeWidth={1.5} />}
              {busy ? "正在整理口述…" : "拼接或合稿后可编辑"}
            </div>
          ) : (
            <textarea
              aria-label="合稿正文"
              className="min-h-0 w-full flex-1 resize-none p-4 leading-relaxed outline-none focus:ring-2 focus:ring-inset focus:ring-notion-blue/40"
              readOnly={locked || active}
              value={text}
              onChange={(event) => setManual(event.target.value)}
            />
          )}
          <div className={footer}>
            <button className={secondary} disabled={!canSend} onClick={() => void copy()}>
              <Copy size={14} />复制
            </button>
            <button className={primary} disabled={!canSend} onClick={() => void run({ type: "arm", text })}>
              <Send size={14} />准备上屏
            </button>
          </div>
        </section>
      </div>
      <p className="text-[12px] text-notion-muted">
        按序拼接不调用 AI。点击「智能合稿」才会将片段交给模型，改口时以最后的意思为准。
      </p>

      <dialog
        ref={dialog} onClose={() => setPrompt(null)} aria-labelledby="compose-confirm"
        className="w-[440px] rounded-lg border border-notion-border bg-white p-5 text-notion-ink shadow-xl backdrop:bg-black/20"
      >
        {prompt && (
          <form className="space-y-4" onSubmit={(event) => { event.preventDefault(); void run(prompt); }}>
            <h2 id="compose-confirm" className="text-[16px] font-semibold">
              {prompt.type === "clear" ? "清空本组口述和合稿？" :
                prompt.type === "edit" ? "编辑片段" :
                prompt.type === "remove" ? (result ? "删除该片段并清除当前合稿？" : "删除该片段？") :
                prompt.type === "collect" ? "录入新片段会清除当前合稿，继续收集？" :
                prompt.type === "join" || prompt.type === "compose" ? "重新生成会覆盖当前合稿，继续？" :
                "更改片段会清除当前合稿，继续？"}
            </h2>
            {prompt.type === "edit" && (
              <>
                <textarea autoFocus aria-label="片段正文" rows={6} value={prompt.text}
                  className="block w-full resize-y rounded-md border border-notion-border p-3 leading-relaxed outline-none focus:border-notion-blue"
                  onChange={(event) => setPrompt({ ...prompt, text: event.target.value })} />
                {result && <p className="text-[13px] text-notion-amber">保存后需要重新合稿。</p>}
              </>
            )}
            <div className="flex justify-end gap-2">
              <button type="button" className={secondary} disabled={pending} onClick={() => dialog.current?.close()}>取消</button>
              <button type="submit" disabled={pending || (prompt.type === "edit" && !prompt.text.trim())}
                className={prompt.type === "clear" || prompt.type === "remove" ? button + "bg-notion-red text-white" : primary}>
                {prompt.type === "clear" ? "确认清空" : prompt.type === "remove" ? "删除" : prompt.type === "edit" ? "保存" : "继续"}
              </button>
            </div>
          </form>
        )}
      </dialog>
    </div>
  );
}
