import { useState, type ReactNode } from "react";
import { Loader2, Send } from "lucide-react";
import type { AnsweredQuestionGroup, ApprovalRequest, QuestionField } from "../../lib/types";
import { useAppStore } from "../../store/appStore";

type Answers = Record<string, string | string[] | boolean>;
export type QuestionDraft = { text: string; answers: Answers; other?: Record<string, string> };

const OTHER_VALUE = "__other__";
const hasOtherOption = (opts?: { value: string; label: string }[]) =>
  Boolean(opts?.some((o) => /^other\b|^something else/i.test(o.label.trim())));

const CARD_SHELL = "rounded-xl border border-[var(--border)] bg-[var(--bg-subtle)]/40";
const INPUT_CLS =
  "w-full rounded-lg border border-[var(--border)] bg-[var(--bg)] px-3 py-1.5 text-[13px] text-[var(--text)] placeholder:text-[var(--text-muted)] focus:border-[var(--accent-ring)] focus:outline-none";

const choiceRowClass = (active: boolean, base: string) =>
  `${base} border text-[13px] transition ${
    active
      ? "border-[var(--accent-ring)] bg-[var(--accent-soft)] text-[var(--text)]"
      : "border-[var(--border)] bg-[var(--bg)]/50 text-[var(--text-secondary)] hover:border-[var(--border-strong)] hover:bg-[var(--surface-hover)] hover:text-[var(--text)]"
  }`;

const optionRowClass = (active: boolean) =>
  choiceRowClass(active, "flex w-full cursor-pointer items-start gap-2.5 rounded-lg px-3 py-2 text-left leading-snug");

function QuestionCardHeader({ count, right }: { count: number; right?: ReactNode }) {
  return (
    <div className="flex items-center justify-between gap-2 border-b border-[var(--border)] px-4 py-2 text-[12px] text-[var(--text-muted)]">
      <span className="inline-flex items-center gap-2">
        <svg aria-hidden="true" viewBox="0 0 16 16" fill="none" className="h-3.5 w-3.5 shrink-0">
          <rect x="1.75" y="1.75" width="12.5" height="12.5" rx="3" stroke="currentColor" strokeWidth="1.25" />
          <path d="M6.25 6.3a1.85 1.85 0 0 1 3.55.72c0 1.05-1.15 1.38-1.55 1.88-.18.22-.25.44-.25.8" stroke="currentColor" strokeWidth="1.25" strokeLinecap="round" />
          <circle cx="8" cy="11.6" r="0.75" fill="currentColor" />
        </svg>
        <span>{count} {count === 1 ? "question" : "questions"}</span>
      </span>
      {right}
    </div>
  );
}

function OptionNumber({ index, active }: { index: number; active: boolean }) {
  return (
    <span
      aria-hidden="true"
      data-index={index}
      className={`mt-0.5 inline-flex h-4 w-4 shrink-0 items-center justify-center rounded text-[11px] font-medium tabular-nums before:content-[attr(data-index)] ${
        active ? "bg-[var(--accent)]/20 text-[var(--accent)]" : "bg-[var(--surface)] text-[var(--text-muted)]"
      }`}
    />
  );
}

function FieldLabel({ label, required, hint, htmlFor, as = "label" }: {
  label: string; required?: boolean; hint?: string; htmlFor?: string; as?: "label" | "legend" | "span";
}) {
  const Tag = as;
  return (
    <div className="flex flex-wrap items-baseline justify-between gap-2">
      <Tag htmlFor={as === "label" ? htmlFor : undefined} className="block text-[13px] font-medium leading-snug text-[var(--text)]">
        {label}
        {required && <span className="ml-0.5 text-[var(--danger)]">*</span>}
      </Tag>
      {hint && <span className="text-[11px] text-[var(--text-muted)]">{hint}</span>}
    </div>
  );
}

function SkipButton({ disabled, onClick }: { disabled: boolean; onClick: () => void }) {
  return (
    <button type="button" disabled={disabled} onClick={onClick} className="rounded-md px-3 py-1.5 text-[13px] font-medium text-[var(--text-secondary)] transition hover:bg-[var(--surface-hover)] hover:text-[var(--text)] disabled:opacity-50">
      Skip
    </button>
  );
}

export function AnsweredQuestionsCard({ group }: { group: AnsweredQuestionGroup }) {
  if (!group.items?.length) return null;
  return (
    <div data-testid="answered-questions-card" className={CARD_SHELL}>
      <QuestionCardHeader count={group.items.length} />
      <div className="divide-y divide-[var(--border)]">
        {group.items.map((item, idx) => (
          <div key={`${group.id}-${idx}`} className="space-y-1 px-4 py-3 text-[13px] leading-snug">
            <p className="font-medium text-[var(--text)]">{item.question}</p>
            {item.skipped ? (
              <p className="italic text-[var(--text-muted)]">Skipped</p>
            ) : (
              <p className="whitespace-pre-wrap break-words text-[var(--text-secondary)]">
                {item.answer}
                {item.write_in && <span className="text-[var(--text-muted)]"> (write-in)</span>}
              </p>
            )}
          </div>
        ))}
      </div>
    </div>
  );
}

export function QuestionCard({ sessionId, question, drafts }: { sessionId: string; question: ApprovalRequest; drafts?: Map<string, QuestionDraft> }) {
  const answerQuestion = useAppStore((s) => s.answerQuestion);
  const fields: QuestionField[] = Array.isArray(question.fields) ? question.fields : [];
  const legacyOptions: string[] = Array.isArray(question.options) ? question.options : [];
  const isStructured = fields.length > 0;
  const allowCustom = question.allow_custom !== false;
  const draftKey = `${sessionId}:${question.approval_id}`;
  const promptText = (question.question || question.detail || "").trim();
  const showIntro = Boolean(isStructured && promptText && !(fields.length === 1 && fields[0].label.trim() === promptText));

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
  const toggleCheckbox = (id: string, opt: string) => {
    setError(null);
    const cur = Array.isArray(values[id]) ? (values[id] as string[]) : [];
    updateAnswers({ ...values, [id]: cur.includes(opt) ? cur.filter((v) => v !== opt) : [...cur, opt] });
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
    if (!Object.keys(resolved).length) return setError("Please answer at least one question or click Skip.");
    await sendAnswer({ answers: resolved }, "Could not submit your response.");
  };

  const submitPlain = async (answerText: string, asCustom = false) => {
    const trimmed = answerText.trim();
    if (!trimmed) return setError("Enter an answer or skip this question.");
    await sendAnswer(asCustom ? { custom_answer: trimmed } : { answer: trimmed }, "Could not submit your answer.");
  };

  const submitSkip = () => void sendAnswer({ skip: true }, "Could not skip this question.");
  const footerHint = question.nonblocking ? "Reply here when ready." : "Choose an option or reply in the composer.";

  return (
    <div data-testid="question-card" className={`my-3 text-sm ${CARD_SHELL}`}>
      <QuestionCardHeader
        count={isStructured ? fields.length : 1}
        right={<span className="text-[11px]">{question.nonblocking ? "Agent continues in background" : "Waiting for your input"}</span>}
      />

      {showIntro && <p className="border-b border-[var(--border)] px-4 py-2.5 text-[13px] leading-snug text-[var(--text-secondary)]">{promptText}</p>}

      {isStructured ? (
        <form onSubmit={submitStructured}>
          <fieldset disabled={busy} className="divide-y divide-[var(--border)]">
            {fields.map((field) => {
              const val = values[field.id];
              const inputId = `q-${question.approval_id}-${field.id}`;
              const baseOpts = field.options ?? [];
              const choiceOpts = allowCustom && !hasOtherOption(baseOpts) ? [...baseOpts, { value: OTHER_VALUE, label: "Other" }] : baseOpts;
              const otherSelected = allowCustom && ((field.type === "radio" || field.type === "select") ? val === OTHER_VALUE : Array.isArray(val) && val.includes(OTHER_VALUE));
              return (
                <div key={field.id} className="space-y-2 px-4 py-3">
                  {field.type === "radio" || field.type === "checkbox" ? (
                    <fieldset className="space-y-2">
                      <FieldLabel as="legend" label={field.label} required={field.required} hint={field.type === "checkbox" ? "Select all that apply" : undefined} />
                      <div className="space-y-1.5">
                        {choiceOpts.map((opt, idx) => {
                          const checked = field.type === "radio" ? val === opt.value : Array.isArray(val) && val.includes(opt.value);
                          return (
                            <label key={opt.value} className={optionRowClass(checked)}>
                              <input
                                type={field.type}
                                name={inputId}
                                value={opt.value}
                                checked={checked}
                                onChange={() => (field.type === "radio" ? setField(field.id, opt.value) : toggleCheckbox(field.id, opt.value))}
                                className="mt-0.5 shrink-0 accent-[var(--accent)]"
                              />
                              <OptionNumber index={idx + 1} active={checked} />
                              <span className="min-w-0 flex-1">{opt.label}</span>
                            </label>
                          );
                        })}
                      </div>
                      {otherSelected && (
                        <input type="text" autoFocus value={otherText[field.id] ?? ""} onChange={(e) => updateOtherText(field.id, e.target.value)} placeholder="Type something else…" aria-label={`Other for ${field.label}`} className={INPUT_CLS} />
                      )}
                    </fieldset>
                  ) : field.type === "confirm" ? (
                    <div className="space-y-2">
                      <FieldLabel as="span" label={field.label} required={field.required} />
                      <div className="flex gap-2">
                        {([["Yes", true], ["No", false]] as const).map(([label, value]) => (
                          <button key={label} type="button" aria-pressed={val === value} onClick={() => setField(field.id, value)} className={choiceRowClass(val === value, "rounded-lg px-3.5 py-1.5 font-medium")}>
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
                            {baseOpts.map((opt) => <option key={opt.value} value={opt.value}>{opt.label}</option>)}
                            {allowCustom && !hasOtherOption(baseOpts) && <option value={OTHER_VALUE}>Other…</option>}
                          </select>
                          {otherSelected && (
                            <input type="text" autoFocus value={otherText[field.id] ?? ""} onChange={(e) => updateOtherText(field.id, e.target.value)} placeholder="Type something else…" aria-label={`Other for ${field.label}`} className={INPUT_CLS} />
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

            <div className="space-y-2.5 px-4 py-2.5">
              {error && <p role="alert" className="text-xs text-[var(--danger)]">{error}</p>}
              <div className="flex flex-wrap items-center justify-between gap-2">
                <div className="flex flex-wrap items-center gap-2">
                  <button type="submit" disabled={busy} className="inline-flex items-center gap-1.5 rounded-md bg-[var(--accent)] px-3 py-1.5 text-[13px] font-medium text-[var(--bg)] transition hover:bg-[var(--accent-strong)] disabled:opacity-50">
                    {busy ? <Loader2 className="h-3 w-3 animate-spin" /> : <Send className="h-3 w-3" />}
                    {busy ? "Submitting…" : "Submit"}
                  </button>
                  <SkipButton disabled={busy} onClick={submitSkip} />
                </div>
                <span className="text-[11px] text-[var(--text-muted)]">{footerHint}</span>
              </div>

              {question.nonblocking === true && allowCustom && (
                <div className="flex items-center gap-2 border-t border-[var(--border)] pt-2.5">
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
            </div>
          </fieldset>
        </form>
      ) : (
        <div>
          <div className="space-y-2.5 px-4 py-3">
            {promptText && <p className="whitespace-pre-wrap text-[13px] font-medium leading-snug text-[var(--text)]">{promptText}</p>}
            {legacyOptions.length > 0 && (
              <div className="space-y-1.5">
                {legacyOptions.map((opt, idx) => (
                  <button key={opt} type="button" disabled={busy} onClick={() => void submitPlain(opt)} className={`${optionRowClass(false)} disabled:opacity-50`}>
                    <OptionNumber index={idx + 1} active={false} />
                    <span className="min-w-0 flex-1">{opt}</span>
                  </button>
                ))}
                {allowCustom && !question.nonblocking && !legacyOptions.some((o) => /^other\b|^something else/i.test(o.trim())) && (
                  <button type="button" disabled={busy} aria-expanded={legacyOtherOpen} onClick={() => setLegacyOtherOpen((v) => !v)} className={`${optionRowClass(legacyOtherOpen)} disabled:opacity-50`}>
                    <OptionNumber index={legacyOptions.length + 1} active={legacyOtherOpen} />
                    <span className="min-w-0 flex-1">Other…</span>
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
              </form>
            ) : null}
          </div>

          <div className="space-y-1.5 border-t border-[var(--border)] px-4 py-2">
            {error && <p role="alert" className="text-xs text-[var(--danger)]">{error}</p>}
            <div className="flex flex-wrap items-center justify-between gap-2">
              {!question.nonblocking ? <SkipButton disabled={busy} onClick={submitSkip} /> : <span />}
              <span className="text-[11px] text-[var(--text-muted)]">{footerHint}</span>
            </div>
          </div>
        </div>
      )}
    </div>
  );
}
