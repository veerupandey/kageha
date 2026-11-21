import { useState } from "react";
import { Loader2, Send } from "lucide-react";
import type { ApprovalRequest, QuestionField } from "../../lib/types";
import { useAppStore } from "../../store/appStore";
import { PromptShell } from "./ApprovalCard";

type Answers = Record<string, string | string[] | boolean>;
export type QuestionDraft = { text: string; answers: Answers; other?: Record<string, string> };

const OTHER_VALUE = "__other__";
const hasOtherOption = (opts?: { value: string; label: string }[]) =>
  Boolean(opts?.some((o) => /^other\b|^something else/i.test(o.label.trim())));

const INPUT_CLS =
  "w-full rounded-md border border-[var(--border)] bg-[var(--bg)] px-2.5 py-1.5 text-sm text-[var(--text)] placeholder:text-[var(--text-muted)] focus:border-[var(--accent-ring)] focus:outline-none";

const choiceBtnClass = (active: boolean) =>
  `rounded-md border text-[13px] transition ${
    active
      ? "border-transparent bg-[var(--accent-soft)] text-[var(--text)]"
      : "border-transparent bg-transparent text-[var(--text-secondary)] hover:bg-[var(--surface-hover)]"
  }`;

function FieldLabel({ label, required, htmlFor, as = "label" }: { label: string; required?: boolean; htmlFor?: string; as?: "label" | "legend" | "span" }) {
  const Tag = as;
  return (
    <Tag htmlFor={as === "label" ? htmlFor : undefined} className="block text-[13px] font-medium text-[var(--text)]">
      {label}
      {required && <span className="ml-0.5 text-[var(--danger)]">*</span>}
    </Tag>
  );
}

function SkipButton({ disabled, onClick }: { disabled: boolean; onClick: () => void }) {
  return (
    <button type="button" disabled={disabled} onClick={onClick} className="rounded-md px-3 py-1.5 text-[13px] font-medium text-[var(--text-secondary)] transition hover:bg-[var(--surface-hover)] disabled:opacity-50">
      Skip
    </button>
  );
}

export function QuestionCard({ sessionId, question, drafts }: { sessionId: string; question: ApprovalRequest; drafts?: Map<string, QuestionDraft> }) {
  const answerQuestion = useAppStore((s) => s.answerQuestion);
  const fields: QuestionField[] = Array.isArray(question.fields) ? question.fields : [];
  const legacyOptions: string[] = Array.isArray(question.options) ? question.options : [];
  const isStructured = fields.length > 0;
  const allowCustom = question.allow_custom !== false;
  const draftKey = `${sessionId}:${question.approval_id}`;

  const [busy, setBusy] = useState(false);
  const [error, setError] = useState<string | null>(null);
  const [freeText, setFreeText] = useState(() => drafts?.get(draftKey)?.text ?? "");
  const [values, setValues] = useState<Answers>(() => drafts?.get(draftKey)?.answers ?? {});
  const [otherText, setOtherText] = useState<Record<string, string>>(() => drafts?.get(draftKey)?.other ?? {});
  const [legacyOtherOpen, setLegacyOtherOpen] = useState(() => Boolean(drafts?.get(draftKey)?.text));

  const saveDraft = (text: string, answers: Answers, other: Record<string, string>) => drafts?.set(draftKey, { text, answers, other });
  const updateAnswers = (answers: Answers) => { setValues(answers); saveDraft(freeText, answers, otherText); };
  const updateFreeText = (next: string) => { setError(null); setFreeText(next); saveDraft(next, values, otherText); };
  const updateOtherText = (id: string, next: string) => {
    setError(null);
    const updated = { ...otherText, [id]: next };
    setOtherText(updated);
    saveDraft(freeText, values, updated);
  };
  const setField = (id: string, val: string | string[] | boolean) => { setError(null); updateAnswers({ ...values, [id]: val }); };
  const toggleCheckbox = (id: string, optionValue: string) => {
    setError(null);
    const cur = Array.isArray(values[id]) ? (values[id] as string[]) : [];
    updateAnswers({ ...values, [id]: cur.includes(optionValue) ? cur.filter((v) => v !== optionValue) : [...cur, optionValue] });
  };

  const sendAnswer = async (payload: { answer?: string; custom_answer?: string; answers?: Answers; skip?: boolean }, fallbackError: string) => {
    setBusy(true);
    setError(null);
    try {
      await answerQuestion(sessionId, question.approval_id, payload);
      drafts?.delete(draftKey);
    } catch (err) {
      setError(err instanceof Error ? err.message : fallbackError);
    } finally {
      setBusy(false);
    }
  };

  const submitStructured = async (e: React.FormEvent) => {
    e.preventDefault();
    const resolved: Answers = {};
    for (const f of fields) {
      const raw = values[f.id];
      if ((f.type === "radio" || f.type === "select") && raw === OTHER_VALUE) {
        const custom = (otherText[f.id] ?? "").trim();
        if (!custom) return setError(`Please type your answer for "${f.label}".`);
        resolved[f.id] = custom;
      } else if (f.type === "checkbox" && Array.isArray(raw)) {
        const picked = raw.filter((v) => v !== OTHER_VALUE);
        if (raw.includes(OTHER_VALUE)) {
          const custom = (otherText[f.id] ?? "").trim();
          if (!custom) return setError(`Please type your answer for "${f.label}".`);
          if (!picked.includes(custom)) picked.push(custom);
        }
        if (picked.length) resolved[f.id] = picked;
      } else if (raw !== undefined) {
        resolved[f.id] = raw;
      }

      if (!f.required) continue;
      const v = resolved[f.id];
      if (f.type === "checkbox" && (!Array.isArray(v) || !v.length)) return setError(`Please choose at least one option for "${f.label}".`);
      if (f.type === "confirm" && typeof v !== "boolean") return setError(`Please select Yes or No for "${f.label}".`);
      if (f.type !== "checkbox" && f.type !== "confirm" && (typeof v !== "string" || !v.trim())) return setError(`Please complete "${f.label}".`);
    }
    await sendAnswer({ answers: resolved }, "Could not submit your response.");
  };

  const submitPlain = async (answerText: string, asCustom = false) => {
    const trimmed = answerText.trim();
    if (!trimmed) return setError("Enter an answer or skip this question.");
    await sendAnswer(asCustom ? { custom_answer: trimmed } : { answer: trimmed }, "Could not submit your answer.");
  };

  const submitSkip = () => void sendAnswer({ skip: true }, "Could not skip this question.");

  return (
    <PromptShell testId="question-card" context={question.question || question.detail}>
      {isStructured ? (
        <form onSubmit={submitStructured} className="mt-3">
          <fieldset disabled={busy} className="space-y-3">
            {fields.map((field) => {
              const val = values[field.id];
              const inputId = `q-${question.approval_id}-${field.id}`;
              return (
                <div key={field.id} className="space-y-1.5">
                  {field.type === "radio" || field.type === "checkbox" ? (
                    <fieldset className="space-y-1.5">
                      <FieldLabel as="legend" label={field.label} required={field.required} />
                      <div className="flex flex-wrap gap-2">
                        {(field.options ?? []).map((opt) => {
                          const checked = field.type === "radio" ? val === opt.value : Array.isArray(val) && val.includes(opt.value);
                          return (
                            <label key={opt.value} className={`inline-flex cursor-pointer items-center gap-2 px-2.5 py-1.5 ${choiceBtnClass(checked)}`}>
                              <input
                                type={field.type === "radio" ? "radio" : "checkbox"}
                                name={inputId}
                                value={opt.value}
                                checked={checked}
                                onChange={() => (field.type === "radio" ? setField(field.id, opt.value) : toggleCheckbox(field.id, opt.value))}
                                className="accent-[var(--accent)]"
                              />
                              <span>{opt.label}</span>
                            </label>
                          );
                        })}
                        {allowCustom && !hasOtherOption(field.options) && (() => {
                          const otherChecked = field.type === "radio" ? val === OTHER_VALUE : Array.isArray(val) && val.includes(OTHER_VALUE);
                          return (
                            <label className={`inline-flex cursor-pointer items-center gap-2 px-2.5 py-1.5 ${choiceBtnClass(otherChecked)}`}>
                              <input
                                type={field.type === "radio" ? "radio" : "checkbox"}
                                name={inputId}
                                value={OTHER_VALUE}
                                checked={otherChecked}
                                onChange={() => (field.type === "radio" ? setField(field.id, OTHER_VALUE) : toggleCheckbox(field.id, OTHER_VALUE))}
                                className="accent-[var(--accent)]"
                              />
                              <span>Other</span>
                            </label>
                          );
                        })()}
                      </div>
                      {allowCustom && ((field.type === "radio" && val === OTHER_VALUE) || (field.type === "checkbox" && Array.isArray(val) && val.includes(OTHER_VALUE))) && (
                        <input
                          type="text"
                          autoFocus
                          value={otherText[field.id] ?? ""}
                          onChange={(e) => updateOtherText(field.id, e.target.value)}
                          placeholder="Type something else…"
                          aria-label={`Other for ${field.label}`}
                          className={INPUT_CLS}
                        />
                      )}
                    </fieldset>
                  ) : field.type === "confirm" ? (
                    <div className="space-y-1">
                      <FieldLabel as="span" label={field.label} required={field.required} />
                      <div className="flex gap-2">
                        {([["Yes", true], ["No", false]] as const).map(([label, value]) => (
                          <button key={label} type="button" aria-pressed={val === value} onClick={() => setField(field.id, value)} className={`px-3 py-1.5 font-medium ${choiceBtnClass(val === value)}`}>
                            {label}
                          </button>
                        ))}
                      </div>
                    </div>
                  ) : (
                    <>
                      <FieldLabel htmlFor={inputId} label={field.label} required={field.required} />
                      {field.type === "textarea" ? (
                        <textarea id={inputId} rows={3} value={typeof val === "string" ? val : ""} onChange={(e) => setField(field.id, e.target.value)} placeholder={field.placeholder || "Type your response…"} className={INPUT_CLS} />
                      ) : field.type === "select" ? (
                        <div className="space-y-1.5">
                          <select id={inputId} value={typeof val === "string" ? val : ""} onChange={(e) => setField(field.id, e.target.value)} className={INPUT_CLS}>
                            <option value="">Select an option…</option>
                            {(field.options ?? []).map((opt) => <option key={opt.value} value={opt.value}>{opt.label}</option>)}
                            {allowCustom && !hasOtherOption(field.options) && <option value={OTHER_VALUE}>Other…</option>}
                          </select>
                          {allowCustom && val === OTHER_VALUE && (
                            <input
                              type="text"
                              autoFocus
                              value={otherText[field.id] ?? ""}
                              onChange={(e) => updateOtherText(field.id, e.target.value)}
                              placeholder="Type something else…"
                              aria-label={`Other for ${field.label}`}
                              className={INPUT_CLS}
                            />
                          )}
                        </div>
                      ) : (
                        <input id={inputId} type="text" value={typeof val === "string" ? val : ""} onChange={(e) => setField(field.id, e.target.value)} placeholder={field.placeholder || "Type your response…"} className={INPUT_CLS} />
                      )}
                    </>
                  )}
                </div>
              );
            })}

            <div className="flex flex-wrap items-center gap-2 pt-1">
              <button type="submit" disabled={busy} className="inline-flex items-center gap-1.5 rounded-md bg-[var(--accent)] px-3 py-1.5 text-[13px] font-medium text-[var(--bg)] transition hover:bg-[var(--accent-strong)] disabled:opacity-50">
                {busy ? <Loader2 className="h-3 w-3 animate-spin" /> : <Send className="h-3 w-3" />}
                {busy ? "Submitting…" : "Submit"}
              </button>
              <SkipButton disabled={busy} onClick={submitSkip} />
            </div>

            {question.nonblocking === true && question.allow_custom !== false && (
              <div className="mt-2.5 flex items-center gap-2 border-t border-[var(--border)] pt-2.5">
                <input
                  type="text"
                  value={freeText}
                  onChange={(e) => updateFreeText(e.target.value)}
                  onKeyDown={(e) => { if (e.key === "Enter" && freeText.trim()) { e.preventDefault(); void submitPlain(freeText, true); } }}
                  placeholder="Or specify a custom response in text…"
                  aria-label="Or specify a custom response in text"
                  className={`min-w-0 flex-1 ${INPUT_CLS}`}
                />
                <button type="button" disabled={busy || !freeText.trim()} onClick={() => void submitPlain(freeText, true)} className="inline-flex items-center gap-1 rounded-md border border-[var(--border)] bg-[var(--bg)] px-2.5 py-1.5 text-[13px] font-medium text-[var(--text)] transition hover:border-[var(--accent)] hover:text-[var(--accent)] disabled:opacity-40">
                  <Send className="h-3 w-3" /> Send text
                </button>
              </div>
            )}
          </fieldset>
        </form>
      ) : (
        <div className="mt-3 space-y-2.5">
          {legacyOptions.length > 0 && (
            <div className="flex flex-wrap gap-1.5">
              {legacyOptions.map((opt) => (
                <button key={opt} type="button" disabled={busy} onClick={() => void submitPlain(opt)} className={`px-3 py-1.5 ${choiceBtnClass(false)} disabled:opacity-50`}>
                  {opt}
                </button>
              ))}
              {allowCustom && !question.nonblocking && !legacyOptions.some((o) => /^other\b|^something else/i.test(o.trim())) && (
                <button type="button" disabled={busy} aria-expanded={legacyOtherOpen} onClick={() => setLegacyOtherOpen((v) => !v)} className={`px-3 py-1.5 ${choiceBtnClass(legacyOtherOpen)} disabled:opacity-50`}>
                  Other…
                </button>
              )}
            </div>
          )}
          {question.nonblocking === true ? (
            <form onSubmit={(e) => { e.preventDefault(); void submitPlain(freeText); }} className="flex items-center gap-2">
              <input type="text" value={freeText} onChange={(e) => updateFreeText(e.target.value)} placeholder="Type your answer…" aria-label="Your answer" className={`min-w-0 flex-1 ${INPUT_CLS}`} />
              <button type="submit" disabled={busy || !freeText.trim()} className="rounded-md bg-[var(--accent-soft)] px-3 py-1.5 text-[13px] font-medium text-[var(--accent)] disabled:opacity-50">Reply</button>
              <SkipButton disabled={busy} onClick={submitSkip} />
            </form>
          ) : legacyOtherOpen ? (
            <form onSubmit={(e) => { e.preventDefault(); void submitPlain(freeText, true); }} className="flex items-center gap-2">
              <input type="text" autoFocus value={freeText} onChange={(e) => updateFreeText(e.target.value)} placeholder="Type something else…" aria-label="Other answer" className={`min-w-0 flex-1 ${INPUT_CLS}`} />
              <button type="submit" disabled={busy || !freeText.trim()} className="inline-flex items-center gap-1 rounded-md bg-[var(--accent)] px-3 py-1.5 text-[13px] font-medium text-[var(--bg)] disabled:opacity-50">
                <Send className="h-3 w-3" /> Send
              </button>
              <SkipButton disabled={busy} onClick={submitSkip} />
            </form>
          ) : <SkipButton disabled={busy} onClick={submitSkip} />}
        </div>
      )}

      <details className="mt-2 text-xs text-[var(--text-muted)]">
        <summary className="w-fit cursor-pointer rounded-md">{question.nonblocking ? "Agent continues in background" : "Waiting for your input"}</summary>
        <p className="mt-1">{question.nonblocking ? "Reply here when ready." : "Choose an option or reply in the composer."}</p>
      </details>
      {error && <p role="alert" className="mt-2 text-xs text-[var(--danger)]">{error}</p>}
    </PromptShell>
  );
}
