import { useCallback, useEffect, useRef, useState } from "react";
import type { ChangeEvent, FormEvent, ReactNode } from "react";
import {
  BookOpen,
  Brain,
  Check,
  ChevronDown,
  ChevronRight,
  Copy,
  Database,
  FilePlus2,
  FileText,
  Folder,
  FolderTree,
  Plus,
  RefreshCw,
  Search,
  Upload,
  X,
} from "lucide-react";
import { api } from "../../lib/api";
import type { SessionFileEntry, ToastItem } from "../../lib/types";
import { useAppStore } from "../../store/appStore";
import { ConfirmButton, RowMenu, EmptyBox, ErrorBanner, FormFooter, ICON_BTN_CLS, INPUT_CLS, ViewDialog } from "./viewPrimitives";
import { MemoryTab, MemoryTabActions, useContinuityMemory } from "./MemoryTab";

type TabId = "memory" | "bases" | "project";

interface KnowledgeSourceMeta { filename: string; chunks?: number; index_status?: string; extraction_error?: string }
interface KnowledgeBaseItem { id: string; engine?: string; chunking?: string; sources?: string[]; files?: KnowledgeSourceMeta[]; stats?: { chunks?: number; sources?: number }; capabilities?: { supported_extensions?: string[] } }
interface KnowledgeBasesPayload { items?: KnowledgeBaseItem[]; knowledge_bases?: KnowledgeBaseItem[] }

const DEFAULT_KB_ACCEPT =
  ".pdf,.docx,.pptx,.xlsx,.xlsm,.md,.markdown,.txt,.json,.jsonl,.csv,.tsv,.yaml,.yml,.toml,.xml,.html,.htm,.css,.js,.ts,.tsx,.jsx,.rs,.py,.go,.java,.c,.cpp,.h,.sql,.sh,.bash,.zsh,.log";

const isSystemKb = (id: string) =>
  id === "agent_memory" || id === "memory_v2_index" || id.startsWith("agent-") || id.startsWith("agent_") || id.startsWith("memory_");

function formatBytes(size?: number): string {
  if (size === undefined || size === null || Number.isNaN(size)) return "";
  if (size < 1024) return `${size} B`;
  if (size < 1024 * 1024) return `${(size / 1024).toFixed(1)} KB`;
  return `${(size / (1024 * 1024)).toFixed(1)} MB`;
}

function CopyButton({ value, copied, onCopy, title, bordered }: {
  value: string; copied: boolean; onCopy: (v: string) => void; title: string; bordered?: boolean;
}) {
  const iconCls = bordered ? "h-3.5 w-3.5" : "h-3 w-3";
  return <button type="button" onClick={() => onCopy(value)} title={title} aria-label={title}
    className={
      bordered
        ? "rounded-md border border-[var(--border)] bg-[var(--surface)] p-1.5 text-[var(--text-secondary)] hover:bg-[var(--surface-hover)]"
        : "rounded p-1 text-[var(--text-muted)] hover:bg-[var(--surface)] hover:text-[var(--text)]"
    }>
    {copied ? <Check className={`${iconCls} text-[var(--success)]`} /> : <Copy className={iconCls} />}
  </button>;
}

interface KnowledgeDocument { kbId: string; filename: string; content: string; revision?: number; editable?: boolean }

function DocumentEditor({ document, editing = false, busy, onChange, onCancel, onSubmit }: {
  document: KnowledgeDocument; editing?: boolean; busy: boolean;
  onChange: (patch: Partial<KnowledgeDocument>) => void; onCancel: () => void; onSubmit: (e: FormEvent) => void;
}) {
  const readOnly = editing && document.editable === false;
  return <form onSubmit={onSubmit} className={editing
    ? "space-y-2 rounded-md border border-[var(--border-strong)] bg-[var(--surface)] p-3"
    : "space-y-2.5 border-t border-[var(--border)] bg-[var(--surface)]/60 p-3.5"}>
    {editing ? (
      <div className="flex items-center justify-between text-control">
        <div className="flex items-center gap-2">
          <span className="font-mono font-medium text-[var(--text)]">{document.filename}</span>
          {readOnly && <span className="rounded bg-[var(--bg-subtle)] px-1.5 py-0.5 text-meta text-[var(--text-muted)]">Extracted preview</span>}
        </div>
        <button type="button" onClick={onCancel} className="text-meta text-[var(--text-muted)] hover:text-[var(--text)]">Close</button>
      </div>
    ) : (
      <input value={document.filename} onChange={(e) => onChange({ filename: e.target.value })}
        placeholder="Filename (e.g. architecture.md)" className={`${INPUT_CLS} px-2.5 font-mono`} />
    )}
    <textarea rows={editing ? 6 : 4} value={document.content} readOnly={readOnly} onChange={(e) => { if (!readOnly) onChange({ content: e.target.value }); }}
      placeholder={editing ? (readOnly ? "No extracted text available for this file." : undefined) : "Paste or write markdown/text content to index…"}
      className={editing
        ? "w-full resize-y rounded-md border border-[var(--border-strong)] bg-[var(--bg-subtle)] p-2 font-mono text-control text-[var(--text)] focus:border-[var(--accent)] focus:outline-none"
        : `${INPUT_CLS} resize-y px-2.5 py-2`} />
    {!readOnly && <FormFooter busy={busy} onCancel={onCancel}
      submitLabel={editing ? (busy ? "Saving…" : "Save changes") : (busy ? "Indexing…" : "Index Document")} />}
  </form>;
}

function KnowledgeField({ label, children }: { label: string; children: ReactNode }) {
  return <label className="block space-y-1">
    <span className="text-meta font-medium text-[var(--text-secondary)]">{label}</span>{children}
  </label>;
}

function FileLink({ path, title, directory, onOpen, project = false }: {
  path: string; title: string; directory?: boolean; onOpen: () => void; project?: boolean;
}) {
  const Icon = directory ? Folder : FileText;
  return <button type="button" onClick={onOpen} title={title}
    className={`flex min-w-0 flex-1 items-center text-left ${project ? "gap-2.5" : "gap-2"}`}>
    <Icon className={`h-3.5 w-3.5 shrink-0 ${directory ? "text-[var(--accent)]" : "text-[var(--text-muted)]"}`} />
    <span className={`truncate font-mono ${project
      ? "text-control text-[var(--text)] hover:text-[var(--accent)]"
      : "text-meta text-[var(--text-secondary)] hover:text-[var(--text)]"}`}>{path}</span>
  </button>;
}

export function KnowledgeView({ onClose }: { onClose: () => void }) {
  const metaProjectRoot = useAppStore((s) => s.meta?.project_root);
  const activeSessionId = useAppStore((s) => s.activeSessionId);
  const activeSessionTitle = useAppStore((s) => (s.activeSessionId ? s.sessionsById[s.activeSessionId]?.title ?? null : null));
  const openFileInInspector = useAppStore((s) => s.openFileInInspector);
  const pushToast = useAppStore((s) => s.pushToast);

  const [tab, setTab] = useState<TabId>("memory");
  const memory = useContinuityMemory(activeSessionId, tab === "memory");
  const [bases, setBases] = useState<KnowledgeBaseItem[]>([]);
  const [loadingBases, setLoadingBases] = useState(true);
  const [kbError, setKbError] = useState<string | null>(null);
  const [showSystem, setShowSystem] = useState(false);
  const [expanded, setExpanded] = useState<Record<string, boolean>>({});
  const [creatingKb, setCreatingKb] = useState(false);
  const [newKb, setNewKb] = useState<{ id: string; chunking: "hierarchical" | "fixed" }>({ id: "", chunking: "hierarchical" });
  const [savingKb, setSavingKb] = useState(false);
  const [uploadingKbId, setUploadingKbId] = useState<string | null>(null);
  const [confirmSource, setConfirmSource] = useState<string | null>(null);
  const [confirmDeleteId, setConfirmDeleteId] = useState<string | null>(null);

  const [kbQueryById, setKbQueryById] = useState<Record<string, string>>({});
  const [kbHitsById, setKbHitsById] = useState<Record<string, Array<{ source?: string; text?: string; citation?: string }>>>({});
  const [searchingKbId, setSearchingKbId] = useState<string | null>(null);
  const [editingSource, setEditingSource] = useState<KnowledgeDocument | null>(null);
  const [savingSource, setSavingSource] = useState(false);
  const [addingDoc, setAddingDoc] = useState<KnowledgeDocument | null>(null);

  const fileInputRef = useRef<HTMLInputElement | null>(null);
  const uploadTargetKbRef = useRef<string | null>(null);

  const [fileQuery, setFileQuery] = useState("");
  const [projectRoot, setProjectRoot] = useState(metaProjectRoot ?? "");
  const [projectFiles, setProjectFiles] = useState<SessionFileEntry[]>([]);
  const [loadingFiles, setLoadingFiles] = useState(false);
  const [filesError, setFilesError] = useState<string | null>(null);
  const [copiedPath, setCopiedPath] = useState<string | null>(null);

  const loadBases = useCallback(async (isCancelled?: () => boolean) => {
    setLoadingBases(true);
    setKbError(null);
    try {
      const raw = (await api.getKnowledgeBases()) as KnowledgeBasesPayload;
      if (isCancelled?.()) return;
      setBases(Array.isArray(raw.items) ? raw.items : Array.isArray(raw.knowledge_bases) ? raw.knowledge_bases : []);
    } catch (err) {
      if (!isCancelled?.()) setKbError(err instanceof Error ? err.message : "Failed to load knowledge bases");
    } finally {
      if (!isCancelled?.()) setLoadingBases(false);
    }
  }, []);

  const loadProjectFiles = useCallback(async (q: string) => {
    setLoadingFiles(true);
    setFilesError(null);
    try {
      const res = await api.listProjectFiles(q, 100);
      setProjectFiles(Array.isArray(res.files) ? res.files : []);
      if (res.project_root) setProjectRoot(res.project_root);
    } catch (err) {
      setFilesError(err instanceof Error ? err.message : "Failed to list project files");
    } finally {
      setLoadingFiles(false);
    }
  }, []);

  useEffect(() => {
    let cancelled = false;
    void loadBases(() => cancelled);
    return () => { cancelled = true; };
  }, [loadBases]);

  useEffect(() => {
    if (tab !== "project") return;
    const handle = window.setTimeout(() => void loadProjectFiles(fileQuery.trim()), fileQuery ? 160 : 0);
    return () => window.clearTimeout(handle);
  }, [tab, fileQuery, loadProjectFiles]);

  const runKbAction = async (
    fn: () => Promise<void>,
    opts: { fallback: string; toast?: Omit<ToastItem, "id">; setBusy?: (v: boolean) => void; reload?: boolean },
  ) => {
    opts.setBusy?.(true);
    setKbError(null);
    try {
      await fn();
      if (opts.toast) pushToast(opts.toast);
      if (opts.reload !== false) await loadBases();
    } catch (err) {
      setKbError(err instanceof Error ? err.message : opts.fallback);
    } finally {
      opts.setBusy?.(false);
    }
  };

  const uploadKbFile = async (kbId: string, files: File[], toast: Omit<ToastItem, "id">, after?: () => void) => {
    await runKbAction(
      async () => {
        for (const file of files) {
          const form = new FormData();
          form.append("file", file, file.name);
          await api.mutateKnowledgeBase(`/api/knowledge-bases/${encodeURIComponent(kbId)}/upload`, "POST", form);
        }
        after?.();
        setExpanded((prev) => ({ ...prev, [kbId]: true }));
      },
      { fallback: "File upload failed", toast, setBusy: (v) => setUploadingKbId(v ? kbId : null) },
    );
  };

  const handleCreateKb = async (e: FormEvent) => {
    e.preventDefault();
    const cleanId = newKb.id.trim().toLowerCase().replace(/[^a-z0-9._-]+/g, "-").replace(/^-+|-+$/g, "");
    if (!cleanId) return setKbError("Enter a valid knowledge base name.");
    await runKbAction(
      async () => {
        await api.mutateKnowledgeBase("/api/knowledge-bases", "POST", { id: cleanId, chunking: newKb.chunking });
        setNewKb((p) => ({ ...p, id: "" }));
        setCreatingKb(false);
      },
      { fallback: "Could not create knowledge base", toast: { title: "Knowledge base created", body: cleanId, tone: "success" }, setBusy: setSavingKb },
    );
  };

  const handleFileChange = async (e: ChangeEvent<HTMLInputElement>) => {
    const files = e.target.files ? Array.from(e.target.files) : [];
    const kbId = uploadTargetKbRef.current;
    uploadTargetKbRef.current = null;
    if (!files.length || !kbId) return;
    await uploadKbFile(kbId, files, {
      title: "Documents indexed",
      body: `Added ${files.length} file${files.length === 1 ? "" : "s"} to ${kbId}`,
      tone: "success",
    });
  };

  const handleAddInlineDoc = async (e: FormEvent) => {
    e.preventDefault();
    if (!addingDoc) return;
    const rawName = addingDoc.filename.trim() || "note.md";
    const safeName = rawName.includes(".") ? rawName : `${rawName}.md`;
    if (!addingDoc.content.trim()) return setKbError("Document content cannot be empty.");
    await uploadKbFile(
      addingDoc.kbId,
      [new File([addingDoc.content], safeName, { type: "text/markdown" })],
      { title: "Document added", body: `${safeName} → ${addingDoc.kbId}`, tone: "success" },
      () => setAddingDoc(null),
    );
  };

  const copyPath = (value: string) => {
    void navigator.clipboard?.writeText(value).then(() => {
      setCopiedPath(value);
      window.setTimeout(() => setCopiedPath((p) => (p === value ? null : p)), 1500);
    });
  };

  const handleSearchKb = async (kbId: string) => {
    const q = (kbQueryById[kbId] ?? "").trim();
    if (!q) return setKbHitsById((p) => ({ ...p, [kbId]: [] }));
    await runKbAction(
      async () => {
        const res = await api.searchKnowledgeBase(kbId, q);
        setKbHitsById((p) => ({ ...p, [kbId]: res.items ?? [] }));
      },
      { fallback: "Knowledge search failed", reload: false, setBusy: (v) => setSearchingKbId(v ? kbId : null) },
    );
  };

  const visibleBases = bases.filter((b) => showSystem || !isSystemKb(b.id));
  const systemCount = bases.filter((b) => isSystemKb(b.id)).length;
  const supportedExts = bases.find((b) => b.capabilities?.supported_extensions?.length)?.capabilities?.supported_extensions;
  const acceptAttr = supportedExts?.length ? supportedExts.map((ext) => `.${ext}`).join(",") : DEFAULT_KB_ACCEPT;

  return <ViewDialog
    title="Knowledge & Project Brain"
    icon={<BookOpen className="h-4 w-4 text-[var(--accent)]" />}
    widthClass="w-[min(760px,94vw)]"
    beforeHeader={
      <input ref={fileInputRef} type="file" multiple
        accept={acceptAttr}
        className="hidden" onChange={(e) => void handleFileChange(e)} />
    }
    tabs={[
      { id: "memory", label: "Memory", icon: <Brain className="h-3.5 w-3.5" /> },
      { id: "bases", label: "Knowledge Bases", icon: <Database className="h-3.5 w-3.5" />, badge: visibleBases.length },
      { id: "project", label: "Project Brain", icon: <FolderTree className="h-3.5 w-3.5" /> },
    ]}
    activeTab={tab}
    onTabChange={setTab}
    onClose={onClose}
    actions={
      tab === "memory" ? (
        <MemoryTabActions memory={memory} />
      ) : tab === "bases" ? (
        <div className="flex items-center gap-1.5">
          {systemCount > 0 && <button type="button" onClick={() => setShowSystem((v) => !v)}
            className="rounded-md border border-[var(--border)] bg-[var(--surface)] px-2.5 py-1 text-meta text-[var(--text-secondary)] hover:bg-[var(--surface-hover)]">
            {showSystem ? "Hide system" : `Show system (${systemCount})`}
          </button>}
          <button type="button" onClick={() => void loadBases()} disabled={loadingBases} title="Refresh knowledge bases" aria-label="Refresh knowledge bases" className={ICON_BTN_CLS}>
            <RefreshCw className={`h-3.5 w-3.5 ${loadingBases ? "animate-spin" : ""}`} />
          </button>
          <button type="button" onClick={() => { setKbError(null); setCreatingKb((v) => !v); }}
            className="inline-flex items-center gap-1 rounded-md bg-[var(--accent)] px-2.5 py-1.5 text-control font-medium text-white transition hover:bg-[var(--accent-strong)]">
            <Plus className="h-3.5 w-3.5" /> New Base
          </button>
        </div>
      ) : (
        <button type="button" onClick={() => void loadProjectFiles(fileQuery.trim())} disabled={loadingFiles} title="Refresh project files" aria-label="Refresh project files" className={ICON_BTN_CLS}>
          <RefreshCw className={`h-3.5 w-3.5 ${loadingFiles ? "animate-spin" : ""}`} />
        </button>
      )
    }
  >
    {tab === "memory" ? (
      <MemoryTab memory={memory} activeSessionId={activeSessionId} activeSessionTitle={activeSessionTitle} />
    ) : tab === "bases" ? (
      <div className="space-y-4">
        <p className="text-body text-[var(--text-secondary)]">Searchable documents the assistant can use as sources. Project Brain shows files in your workspace.</p>
        <ErrorBanner message={kbError} />

        {creatingKb && <form onSubmit={(e) => void handleCreateKb(e)} className="space-y-3 rounded-xl border border-[var(--border-strong)] bg-[var(--bg-subtle)] p-4">
          <div className="text-control font-semibold text-[var(--text)]">Create Knowledge Base</div>
          <div className="grid gap-3 sm:grid-cols-2">
            <KnowledgeField label="Base ID">
              <input required autoFocus value={newKb.id} onChange={(e) => setNewKb((p) => ({ ...p, id: e.target.value }))}
                placeholder="runbooks, product-docs, notes…" className={INPUT_CLS} />
            </KnowledgeField>
            <KnowledgeField label="Chunking Strategy">
              <select value={newKb.chunking}
                onChange={(e) => setNewKb((p) => ({ ...p, chunking: e.target.value as "hierarchical" | "fixed" }))}
                className={`${INPUT_CLS} px-2.5`}>
                <option value="hierarchical">Hierarchical (recommended)</option>
                <option value="fixed">Fixed window</option>
              </select>
            </KnowledgeField>
          </div>
          <FormFooter busy={savingKb} onCancel={() => { setCreatingKb(false); setNewKb((p) => ({ ...p, id: "" })); }}
            submitLabel={savingKb ? "Creating…" : "Create"} />
        </form>}

        {loadingBases && bases.length === 0 ? (
          <div className="py-10 text-center text-control text-[var(--text-muted)]">Loading knowledge bases…</div>
        ) : visibleBases.length === 0 ? (
          <EmptyBox title="No knowledge bases yet"
            subtitle="Create a knowledge base and upload documents so Kageha can ground answers in your files." />
        ) : (
          <div className="space-y-2.5">
            {visibleBases.map((kb) => {
              const sources = kb.sources ?? [];
              const sourceCount = kb.stats?.sources ?? sources.length;
              const chunkCount = kb.stats?.chunks ?? 0;
              const isOpen = Boolean(expanded[kb.id]);
              const isUploading = uploadingKbId === kb.id;
              const isAddingDoc = addingDoc?.kbId === kb.id;

              return <div key={kb.id} className="rounded-xl border border-[var(--border)] bg-[var(--bg-subtle)]">
                <div className="flex items-center justify-between gap-3 p-3.5">
                  <button type="button" onClick={() => setExpanded((p) => ({ ...p, [kb.id]: !p[kb.id] }))}
                    className="flex min-w-0 flex-1 items-center gap-2.5 text-left">
                    {isOpen ? <ChevronDown className="h-3.5 w-3.5 shrink-0 text-[var(--text-muted)]" /> : <ChevronRight className="h-3.5 w-3.5 shrink-0 text-[var(--text-muted)]" />}
                    <div className="min-w-0 flex-1">
                      <div className="flex flex-wrap items-center gap-2">
                        <span className="truncate font-mono text-control font-semibold text-[var(--text)]">{kb.id}</span>
                        {kb.chunking && <span className="rounded-full border border-[var(--border)] bg-[var(--surface)] px-2 py-0.5 text-meta text-[var(--text-muted)]">
                          {kb.chunking === "hierarchical" ? "By section" : kb.chunking === "fixed" ? "Fixed size" : kb.chunking}
                        </span>}
                      </div>
                      <div className="mt-0.5 text-meta text-[var(--text-muted)]">
                        {sourceCount} document{sourceCount === 1 ? "" : "s"} · {chunkCount} chunk{chunkCount === 1 ? "" : "s"}
                      </div>
                    </div>
                  </button>

                  <div className="flex shrink-0 items-center gap-1">
                    <button type="button" disabled={isUploading}
                      onClick={() => {
                        uploadTargetKbRef.current = kb.id;
                        if (fileInputRef.current) {
                          fileInputRef.current.value = "";
                          fileInputRef.current.click();
                        }
                      }} title="Upload files" aria-label="Upload files"
                      className="inline-flex items-center gap-1 rounded-md border border-[var(--border)] bg-[var(--surface)] px-2 py-1 text-meta font-medium text-[var(--text-secondary)] transition hover:bg-[var(--surface-hover)] hover:text-[var(--text)] disabled:opacity-50">
                      <Upload className="h-3 w-3" /> {isUploading ? "Uploading…" : "Upload"}
                    </button>
                    <button type="button" disabled={isUploading}
                      onClick={() => setAddingDoc(isAddingDoc ? null : { kbId: kb.id, filename: "", content: "" })}
                      title="Add text/markdown document" aria-label="Add text/markdown document"
                      className={ICON_BTN_CLS}>
                      <FilePlus2 className="h-3.5 w-3.5" />
                    </button>
                    {confirmDeleteId === kb.id ? (
                      <ConfirmButton active label="Delete knowledge base" confirmLabel="Delete" onStart={() => {}} onCancel={() => setConfirmDeleteId(null)} onConfirm={() => void runKbAction(async () => {
                        await api.mutateKnowledgeBase(`/api/knowledge-bases/${encodeURIComponent(kb.id)}`, "DELETE"); setConfirmDeleteId(null);
                      }, { fallback: "Could not delete knowledge base", toast: { title: "Knowledge base deleted", body: kb.id, tone: "info" } })} />
                    ) :
                      (
                      <RowMenu label={`Options for ${kb.id}`} items={[{ label: "Delete knowledge base", danger: true, onSelect: () => setConfirmDeleteId(kb.id) }]} />
                    )}

                  </div>
                </div>

                {isAddingDoc && addingDoc && <DocumentEditor document={addingDoc} busy={isUploading}
                  onChange={(patch) => setAddingDoc((doc) => doc && { ...doc, ...patch })}
                  onSubmit={(e) => void handleAddInlineDoc(e)} onCancel={() => setAddingDoc(null)} />}

                {isOpen && <div className="space-y-2.5 border-t border-[var(--border)] px-3.5 py-2.5">
                  {sources.length > 0 && <form onSubmit={(e) => { e.preventDefault(); void handleSearchKb(kb.id); }} className="flex items-center gap-1.5">
                    <div className="flex min-w-0 flex-1 items-center gap-1.5 rounded-md border border-[var(--border)] bg-[var(--surface)] px-2.5 py-1">
                      <Search className="h-3 w-3 shrink-0 text-[var(--text-muted)]" />
                      <input value={kbQueryById[kb.id] ?? ""}
                        onChange={(e) => setKbQueryById((p) => ({ ...p, [kb.id]: e.target.value }))}
                        placeholder={`Search inside ${kb.id}…`}
                        className="w-full bg-transparent text-control text-[var(--text)] placeholder:text-[var(--text-muted)] focus:outline-none" />
                    </div>
                    <button type="submit" disabled={searchingKbId === kb.id}
                      className="rounded-md border border-[var(--border)] bg-[var(--surface)] px-2.5 py-1 text-meta font-medium text-[var(--text-secondary)] hover:bg-[var(--surface-hover)] hover:text-[var(--text)] disabled:opacity-50">
                      {searchingKbId === kb.id ? "Searching…" : "Search"}
                    </button>
                  </form>}

                  {(kbHitsById[kb.id]?.length ?? 0) > 0 && <div className="space-y-1.5 rounded-md border border-[var(--border)] bg-[var(--surface)] p-2.5">
                    <div className="flex items-center justify-between text-meta font-medium text-[var(--text-muted)]">
                      <span>{kbHitsById[kb.id].length} matching passages</span>
                      <button type="button" onClick={() => setKbHitsById((p) => ({ ...p, [kb.id]: [] }))} className="hover:text-[var(--text)]">
                        Clear
                      </button>
                    </div>
                    {kbHitsById[kb.id].slice(0, 5).map((hit, idx) => (
                      <div key={idx} className="rounded-md bg-[var(--bg-subtle)] p-2 text-meta">
                        <p className="line-clamp-3 text-[var(--text-secondary)]">{hit.text}</p>
                        {(hit.source || hit.citation) && <p className="mt-1 font-mono text-meta text-[var(--text-muted)]">{hit.source || hit.citation}</p>}
                      </div>
                    ))}
                  </div>}

                  {editingSource?.kbId === kb.id && <DocumentEditor document={editingSource} editing busy={savingSource}
                    onChange={(patch) => setEditingSource((doc) => doc && { ...doc, ...patch })}
                    onCancel={() => setEditingSource(null)} onSubmit={(e) => {
                      e.preventDefault();
                      void runKbAction(async () => {
                        await api.saveKnowledgeSource(editingSource.kbId, editingSource.filename, editingSource.content, editingSource.revision);
                        setEditingSource(null);
                      }, { fallback: "Could not save document", toast: { title: "Document updated", body: editingSource.filename, tone: "success" }, setBusy: setSavingSource });
                    }} />}

                  {sources.length === 0 ? (
                    <div className="py-2 text-meta text-[var(--text-muted)]">No documents indexed yet. Use Upload or Add Note above.</div>
                  ) : (
                    <div className="space-y-1">
                      {sources.map((src) => {
                        const meta = kb.files?.find((f) => f.filename === src);
                        const unindexed = meta?.index_status === "failed" || meta?.index_status === "unextractable";
                        return <div key={src} className="flex items-center justify-between gap-2 rounded-md px-2 py-1.5 text-control hover:bg-[var(--surface-hover)]">
                          <FileLink path={src} title={unindexed && meta?.extraction_error ? `${src} — ${meta.extraction_error}` : `Preview / edit ${src}`} onOpen={() => void runKbAction(async () => {
                            const res = await api.getKnowledgeSource(kb.id, src);
                            setEditingSource({ kbId: kb.id, filename: res.filename || src, content: res.content, revision: res.revision, editable: res.editable });
                          }, { fallback: "Could not load document", reload: false })} />
                          {meta && <span title={meta.extraction_error || `${meta.chunks ?? 0} chunks`}
                            className={`shrink-0 rounded px-1.5 py-0.5 text-[11px] font-medium ${unindexed ? "bg-red-500/15 text-red-400" : "bg-[var(--bg-subtle)] text-[var(--text-muted)]"}`}>
                            {unindexed ? meta.index_status : `${meta.chunks ?? 0} chunks`}
                          </span>}
                          {confirmSource === `${kb.id}/${src}` ? (
                            <ConfirmButton active label="Remove document" confirmLabel="Remove" onStart={() => {}} onCancel={() => setConfirmSource(null)} onConfirm={() => void runKbAction(async () => {
                              await api.mutateKnowledgeBase(`/api/knowledge-bases/${encodeURIComponent(kb.id)}/sources/${encodeURIComponent(src)}`, "DELETE"); setConfirmSource(null);
                            }, { fallback: "Could not delete document", toast: { title: "Document removed", body: src, tone: "info" } })} />
                          ) :
                            (
                            <RowMenu label={`Options for ${src}`} items={[{ label: "Remove document", danger: true, onSelect: () => setConfirmSource(`${kb.id}/${src}`) }]} />
                          )}

                        </div>;
                      })}
                    </div>
                  )}
                </div>}
              </div>;
            })}
          </div>
        )}
      </div>
    ) : (
      <div className="space-y-3.5">
        <div className="flex items-center justify-between gap-3 rounded-md border border-[var(--border)] bg-[var(--bg-subtle)] px-3.5 py-2.5">
          <div className="min-w-0">
            <div className="text-meta font-semibold tracking-wide text-[var(--text-muted)] uppercase">Workspace Root</div>
            <div className="truncate font-mono text-control text-[var(--text)]">{projectRoot || "Active project workspace"}</div>
          </div>
          <div className="flex shrink-0 items-center gap-2">
            <span className="text-meta text-[var(--text-muted)]">
              {projectFiles.length} files shown{projectFiles.length === 100 ? " (first 100)" : ""}
            </span>
            {projectRoot && <CopyButton value={projectRoot} copied={copiedPath === projectRoot} onCopy={copyPath} title="Copy workspace path" bordered />}
          </div>
        </div>

        <div className="flex items-center gap-2 rounded-md border border-[var(--border-strong)] bg-[var(--bg-subtle)] px-3 py-2">
          <Search className="h-3.5 w-3.5 text-[var(--text-muted)]" />
          <input value={fileQuery} onChange={(e) => setFileQuery(e.target.value)}
            placeholder="Filter workspace files by name or path…"
            className="w-full bg-transparent text-control text-[var(--text)] placeholder:text-[var(--text-muted)] focus:outline-none" />
          {fileQuery && <button type="button" aria-label="Clear file filter" onClick={() => setFileQuery("")} className="text-[var(--text-muted)] hover:text-[var(--text)]">
            <X className="h-3.5 w-3.5" />
          </button>}
        </div>

        <ErrorBanner message={filesError} />

        {loadingFiles && projectFiles.length === 0 ? (
          <div className="py-10 text-center text-control text-[var(--text-muted)]">Scanning project files…</div>
        ) : projectFiles.length === 0 ? (
          <EmptyBox>{fileQuery ? `No workspace files match “${fileQuery}”.` : "No files returned for this workspace."}</EmptyBox>
        ) : (
          <div className="divide-y divide-[var(--border)] overflow-hidden rounded-xl border border-[var(--border)] bg-[var(--bg-subtle)]">
            {projectFiles.map((file) => {
              const displayPath = file.path || file.name;
              return <div key={displayPath} className="flex items-center justify-between gap-3 px-3.5 py-2 transition hover:bg-[var(--surface-hover)]">
                <FileLink path={displayPath} directory={file.is_dir} project
                  title={file.is_dir ? displayPath : `Open ${displayPath} in Files`}
                  onOpen={() => { if (!file.is_dir) { openFileInInspector(displayPath); onClose(); } }} />
                <div className="flex shrink-0 items-center gap-2">
                  {file.size !== undefined && !file.is_dir && <span className="text-meta text-[var(--text-muted)]">{formatBytes(file.size)}</span>}
                  <CopyButton value={displayPath} copied={copiedPath === displayPath} onCopy={copyPath} title="Copy relative path" />
                </div>
              </div>;
            })}
          </div>
        )}
      </div>
    )}
  </ViewDialog>;
}
