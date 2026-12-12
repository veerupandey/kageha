import { useEffect, useId, useRef, useState } from "react";
import * as Dialog from "@radix-ui/react-dialog";
import { Blocks, Cpu, Plug, Server, Settings, ShieldCheck, X } from "lucide-react";
import { ModelsTab } from "./settings/ModelsTab";
import { PermissionsTab } from "./settings/PermissionsTab";
import { McpIntegrationsTab } from "./settings/McpIntegrationsTab";
import { RemoteHostsTab } from "./settings/RemoteHostsTab";
import { useAppStore } from "../../store/appStore";
import { Button } from "./viewPrimitives";
import { Section } from "./settings/shared";
import { ExtensionsTab } from "./settings/ExtensionsTab";

function GeneralTab() {
  const theme = useAppStore((s) => s.theme);
  const setTheme = useAppStore((s) => s.setTheme);
  return <Section title="Appearance" description="Theme for this browser.">
    <div className="flex gap-2" role="group" aria-label="Theme">{(["dark", "light"] as const).map((mode) =>
      <Button key={mode} aria-pressed={theme === mode} onClick={() => setTheme(mode)} className={theme === mode ? "bg-[var(--surface-active)] text-[var(--text)]" : ""}>{mode === "dark" ? "Dark" : "Light"}</Button>
    )}</div>
  </Section>;
}

const tabs = [
  { id: "general", label: "General", description: "Preferences for this browser", icon: Settings, content: GeneralTab },
  { id: "models", label: "Models", description: "Models and provider connections", icon: Cpu, content: ModelsTab },
  { id: "permissions", label: "Permissions", description: "Autonomy and approvals", icon: ShieldCheck, content: PermissionsTab },
  { id: "integrations", label: "MCP & integrations", description: "Tools and connected services", icon: Plug, content: McpIntegrationsTab },
  { id: "remote", label: "Remote VMs", description: "SSH Linux machines, browser, and desktop", icon: Server, content: RemoteHostsTab },
  { id: "extensions", label: "Extensions", description: "Skills, plugins, hooks, and personas", icon: Blocks, content: ExtensionsTab },
] as const;

let requestedTab = "models";
export function openSettingsTab(tab: typeof tabs[number]["id"]) {
  requestedTab = tab;
  useAppStore.getState().setActiveView("settings");
}

export function SettingsDialog({ onClose }: { onClose: () => void }) {
  const [selected, setSelected] = useState(() => tabs.findIndex((tab) => tab.id === requestedTab));
  useEffect(() => { requestedTab = "models"; }, []);
  const id = useId();
  const nav = useRef<HTMLDivElement>(null);
  const active = tabs[selected];
  const Content = active.content;

  return <Dialog.Root open onOpenChange={(open) => { if (!open) onClose(); }}>
    <Dialog.Portal>
      <Dialog.Overlay className="fixed inset-0 z-50 bg-black/50 backdrop-blur-[2px]" />
      <Dialog.Content className="fixed top-1/2 left-1/2 z-50 flex h-[min(760px,92dvh)] w-[min(960px,96vw)] -translate-x-1/2 -translate-y-1/2 flex-col overflow-hidden rounded-xl border border-[var(--border-strong)] bg-[var(--bg)] text-[var(--text)] shadow-2xl focus:outline-none">
        <header className="flex shrink-0 items-center justify-between border-b border-[var(--border)] px-5 py-4 sm:px-6">
          <div><Dialog.Title className="text-lg font-semibold tracking-tight">Settings</Dialog.Title>
            <Dialog.Description className="mt-0.5 text-control text-[var(--text-secondary)]">Configure your assistant and its connections.</Dialog.Description></div>
          <Dialog.Close className="rounded-md p-2 text-[var(--text-secondary)] hover:bg-[var(--surface-hover)] hover:text-[var(--text)] focus-visible:outline-2 focus-visible:outline-[var(--accent)]" aria-label="Close settings"><X aria-hidden="true" className="h-5 w-5" /></Dialog.Close>
        </header>
        <div className="flex min-h-0 flex-1">
          <div ref={nav} role="tablist" aria-label="Settings sections" aria-orientation="vertical"
            className="sticky top-0 w-14 shrink-0 space-y-1 border-r border-[var(--border)] bg-[var(--bg-subtle)] p-1.5 pt-4 sm:w-52 sm:p-3 sm:pt-5"
            onKeyDown={(event) => {
              let next = selected;
              if (event.key === "ArrowDown") next = (selected + 1) % tabs.length;
              else if (event.key === "ArrowUp") next = (selected + tabs.length - 1) % tabs.length;
              else if (event.key === "Home") next = 0;
              else if (event.key === "End") next = tabs.length - 1;
              else return;
              event.preventDefault();
              setSelected(next);
              nav.current?.querySelectorAll<HTMLButtonElement>('[role="tab"]')[next]?.focus();
            }}>
            {tabs.map((tab, index) => <button key={tab.id} id={`${id}-${tab.id}`} type="button" role="tab" aria-selected={selected === index}
              aria-controls={`${id}-panel-${tab.id}`} tabIndex={selected === index ? 0 : -1} title={tab.label} onClick={() => setSelected(index)}
              className={`flex w-full items-center justify-center gap-2.5 rounded-md px-2 py-2.5 text-left text-sm focus-visible:outline-2 focus-visible:outline-[var(--accent)] sm:justify-start sm:px-3 ${selected === index ? "bg-[var(--accent-soft)] font-medium text-[var(--accent)]" : "text-[var(--text-secondary)] hover:bg-[var(--surface-hover)] hover:text-[var(--text)]"}`}>
              <tab.icon aria-hidden="true" className="h-4 w-4 shrink-0" /><span className="sr-only sm:not-sr-only">{tab.label}</span>
            </button>)}
          </div>
          <div key={active.id} id={`${id}-panel-${active.id}`} role="tabpanel" aria-labelledby={`${id}-${active.id}`} tabIndex={0}
            className="min-w-0 flex-1 overflow-y-scroll overscroll-contain [scrollbar-gutter:stable] p-4 focus-visible:outline-2 focus-visible:outline-inset focus-visible:outline-[var(--accent)] sm:p-7">
            <div className="mx-auto max-w-2xl"><h2 className="text-xl font-semibold tracking-tight">{active.label}</h2>
              <p className="mt-1 mb-7 text-sm text-[var(--text-secondary)]">{active.description}</p><Content /></div>
          </div>
        </div>
      </Dialog.Content>
    </Dialog.Portal>
  </Dialog.Root>;
}
