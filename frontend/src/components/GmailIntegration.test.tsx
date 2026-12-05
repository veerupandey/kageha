import "@testing-library/jest-dom/vitest";
import { fireEvent, render, screen, waitFor, within } from "@testing-library/react";
import { beforeEach, describe, expect, it, vi } from "vitest";
import { GmailIntegration } from "./GmailIntegration";
import { api } from "../api/client";

vi.mock("../api/client", () => ({ api: vi.fn() }));
const base = "/api/integrations/gmail";
const commands = "/api/email-commands";
const empty = { connected: false, configured: false, email: "", agents: [] as string[], pending: false, authorization_error: "", redirect_uri: "" };
let connection = { ...empty };
beforeEach(() => {
  connection = { ...empty };
  vi.mocked(api).mockReset();
  vi.mocked(api).mockImplementation(async (path, opts) => {
    if (path === "/api/agents") return { agents: [{ id: "main", name: "Main Agent" }] } as never;
    if (path === base && opts?.method === "DELETE") {
      connection = { ...empty };
      return connection as never;
    }
    if (path === base) return connection as never;
    if (path === commands) return { state: "unconfigured", accounts: connection.connected ?
      [{ id: "gmail", email: connection.email, send_enabled: false }] : [] } as never;
    if (path === base + "/setup") return { client_id: "", secret_configured: false, redirect_uri: "", source: "environment", configured: false } as never;
    if (path === base + "/access") {
      connection = { ...connection, agents: JSON.parse(opts?.body as string).agents };
      return connection as never;
    }
    if (path === base + "/connect") return { authorization_url: "https://accounts.google.com/o/oauth2/v2/auth?state=test" } as never;
    if (path === base + "/cancel") return connection as never;
    throw new Error("Unexpected route");
  });
});

describe("Gmail integration", () => {
  it("shows setup guidance when Google OAuth is not configured", async () => {
    render(<GmailIntegration />);
    fireEvent.click(screen.getByRole("button", { name: /^Gmail / }));
    expect(await screen.findByText("Google sign-in needs setup")).toBeInTheDocument();
    expect(screen.queryByRole("button", { name: "Connect with Google" })).not.toBeInTheDocument();
  });

  it("provides a fallback sign-in link when popups are blocked and allows cancellation", async () => {
    connection = { ...empty, configured: true };
    const popup = vi.spyOn(window, "open").mockReturnValue(null);
    render(<GmailIntegration />);
    fireEvent.click(screen.getByRole("button", { name: /^Gmail / }));
    fireEvent.click(await screen.findByRole("button", { name: "Connect your Gmail" }));
    expect(await screen.findByRole("link", { name: "Open Google sign-in" })).toHaveAttribute("href", "https://accounts.google.com/o/oauth2/v2/auth?state=test");
    fireEvent.click(screen.getByRole("button", { name: "Cancel sign-in" }));
    await waitFor(() => expect(screen.queryByText("Finish connecting on Google")).not.toBeInTheDocument());
    expect(api).toHaveBeenCalledWith(base + "/cancel", { method: "POST" });
    popup.mockRestore();
  });

  it("preserves automatic main access and disconnects", async () => {
    connection = { ...empty, connected: true, configured: true, email: "reader@example.com", agents: ["main"] };
    render(<GmailIntegration />);
    fireEvent.click(screen.getByRole("button", { name: /^Gmail / }));
    fireEvent.click(await screen.findByText("Manage Gmail accounts and agent access"));
    expect(await screen.findByLabelText("Main Agent")).toBeChecked();
    expect(screen.getByLabelText("Main Agent")).toBeDisabled();
    fireEvent.click(screen.getByRole("button", { name: "Save Gmail access" }));
    await screen.findByText(/Gmail access saved/);
    expect(api).toHaveBeenCalledWith(base + "/access", { method: "PUT", body: JSON.stringify({ agents: ["main"], expected_agents: ["main"] }) });
    fireEvent.click(screen.getByRole("button", { name: "Disconnect Gmail" }));
    await screen.findByText(/Gmail disconnected from Kageha/);
    expect(screen.queryByText("reader@example.com")).not.toBeInTheDocument();
  });

  it("opens a connected legacy account without an assignment list", async () => {
    connection = { ...empty, connected: true, configured: true, email: "reader@example.com" };
    Reflect.deleteProperty(connection, "agents");
    render(<GmailIntegration />);
    fireEvent.click(screen.getByRole("button", { name: /^Gmail / }));
    fireEvent.click(await screen.findByText("Manage Gmail accounts and agent access"));
    expect(await screen.findByText(/0 agents assigned/)).toBeVisible();
    expect(await screen.findByLabelText("Main Agent")).not.toBeChecked();
  });

  it("checks, labels, and disconnects the selected account independently", async () => {
    const second = { ...empty, id: "gmail-secondary", connected: true, configured: true,
      email: "work@example.com", agents: ["main"] };
    const primary = { ...second, id: "gmail", email: "personal@example.com" };
    const endpoint = `${base}/accounts/${second.id}`;
    vi.mocked(api).mockImplementation(async (path, opts) => {
      if (path === "/api/agents") return { agents: [] } as never;
      if (path === base + "/setup") return { client_id: "fixture-client", secret_configured: true, configured: true } as never;
      if (path === base) return { ...primary, accounts: [second] } as never;
      if (path === commands) return { state: "unconfigured", accounts: [] } as never;
      if (path === endpoint + "/check") return second as never;
      if (path === endpoint + "/label") return { label: "Work", revision: 2 } as never;
      if (path === endpoint && opts?.method === "DELETE") return empty as never;
      throw new Error(`Unexpected route ${path}`);
    });
    render(<GmailIntegration />);
    fireEvent.click(screen.getByRole("button", { name: "Gmail integration" }));
    fireEvent.click(await screen.findByText("Manage Gmail accounts and agent access"));
    const picker = await screen.findByLabelText("Gmail account");
    expect(picker).toHaveValue("gmail");
    fireEvent.change(picker, { target: { value: second.id } });
    fireEvent.click(screen.getByRole("button", { name: "Check Gmail connection" }));
    await screen.findByText("Gmail connection is working.");
    expect(api).toHaveBeenCalledWith(endpoint + "/check", { method: "POST" });
    fireEvent.change(screen.getByLabelText("Account label"), { target: { value: "Work" } });
    fireEvent.click(screen.getByRole("button", { name: "Save label" }));
    expect(await screen.findByRole("option", { name: "Work · work@example.com" })).toHaveValue(second.id);
    expect(api).toHaveBeenCalledWith(endpoint + "/label", { method: "PUT", body: JSON.stringify({ label: "Work" }) });
    fireEvent.click(screen.getByRole("button", { name: "Disconnect Gmail" }));
    await screen.findByText(/Gmail disconnected from Kageha/);
    expect(api).toHaveBeenCalledWith(endpoint, { method: "DELETE" });
    expect(within(document.getElementById("gmail-account-access")!).getByText("personal@example.com")).toBeVisible();
  });

  it("shows connection errors without claiming success", async () => {
    vi.mocked(api).mockRejectedValue(new Error("Unavailable"));
    render(<GmailIntegration />);
    fireEvent.click(screen.getByRole("button", { name: /^Gmail / }));
    expect(await screen.findByRole("alert")).toHaveTextContent("Unavailable");
  });

  it("reconnects the saved owner account even when the sending mailbox is selected", async () => {
    const popup = vi.spyOn(window, "open").mockReturnValue(null);
    const previous = vi.mocked(api).getMockImplementation()!;
    const sender = { ...empty, id: "gmail-sender", configured: true, connected: true, send_enabled: true, email: "sender@example.com" };
    vi.mocked(api).mockImplementation(async (path, opts) => {
      if (path === base) return { ...empty, configured: true, accounts: [sender] } as never;
      if (path === commands) return { state: "reconnect", owner: "gmail", owner_email: "owner@example.com",
        mailbox: sender.id, mailbox_email: sender.email, accounts: [sender] } as never;
      return previous(path, opts);
    });
    render(<GmailIntegration />);
    fireEvent.click(screen.getByRole("button", { name: "Gmail integration" }));
    const owner = within(await screen.findByRole("group", { name: "Your Gmail" }));
    const mailbox = within(screen.getByRole("group", { name: "Kageha mailbox" }));
    expect(owner.getByText("owner@example.com")).toBeVisible();
    expect(owner.getByText("Reconnect needed")).toBeVisible();
    expect(mailbox.getByText("Connected")).toBeVisible();
    expect(screen.getByText("Delivery needs attention")).toBeVisible();
    fireEvent.click(owner.getByRole("button", { name: "Reconnect your Gmail" }));
    expect(await screen.findByText(/Choose the personal Gmail account/)).toBeVisible();
    expect(api).toHaveBeenCalledWith(base + "/connect", { method: "POST" });
    popup.mockRestore();
  });

  it("connects a separate sending account and requests send access for that same account", async () => {
    const popup = vi.spyOn(window, "open").mockReturnValue(null);
    const previous = vi.mocked(api).getMockImplementation()!;
    const owner = { ...empty, id: "gmail", configured: true, connected: true, email: "owner@example.com" };
    const sender = { ...owner, id: "gmail-sender", email: "sender@example.com", send_enabled: false };
    const senderEndpoint = `${base}/accounts/${sender.id}`;
    let authorizedSender = false;
    vi.mocked(api).mockImplementation(async (path, opts) => {
      if (path === base) return owner as never;
      if (path === commands) return { state: "unconfigured", accounts: authorizedSender ? [owner, sender] : [owner] } as never;
      if (path === base + "/accounts") return { account: sender.id, authorization_url: "https://accounts.google.com/o/oauth2/v2/auth?state=sender" } as never;
      if (path === senderEndpoint) { authorizedSender = true; return sender as never; }
      if (path === senderEndpoint + "/connect") return { authorization_url: "https://accounts.google.com/o/oauth2/v2/auth?state=send" } as never;
      return previous(path, opts);
    });
    render(<GmailIntegration />);
    fireEvent.click(screen.getByRole("button", { name: "Gmail integration" }));
    fireEvent.click(await screen.findByRole("button", { name: "Connect Kageha mailbox" }));
    expect(await screen.findByText(/Choose the separate Gmail account/)).toBeVisible();
    expect(api).toHaveBeenCalledWith(base + "/accounts", { method: "POST" });
    const allow = await screen.findByRole("button", { name: "Allow Kageha mailbox to send" }, { timeout: 4000 });
    expect(screen.getByRole("button", { name: "Save mailbox pairing" })).toBeDisabled();
    fireEvent.click(allow);
    await waitFor(() => expect(api).toHaveBeenCalledWith(senderEndpoint + "/connect", {
      method: "POST", body: JSON.stringify({ enable_send: true }),
    }));
    popup.mockRestore();
  }, 6000);

  it("guides recovery through pausing, saving the verified pair, and enabling email commands", async () => {
    const previous = vi.mocked(api).getMockImplementation()!;
    const owner = { ...empty, id: "gmail", configured: true, connected: true, email: "owner@example.com" };
    const sender = { ...owner, id: "gmail-sender", email: "sender@example.com", send_enabled: true };
    let state = "reconnect";
    vi.mocked(api).mockImplementation(async (path, opts) => {
      if (path === base) return { ...owner, accounts: [sender] } as never;
      if (path === commands) {
        const op = opts?.body ? JSON.parse(String(opts.body)).op : undefined;
        if (op === "configure") state = "paused";
        if (op === "enable") state = "enabled";
        return { state, owner: owner.id, mailbox: sender.id, accounts: [owner, sender] } as never;
      }
      return previous(path, opts);
    });
    render(<GmailIntegration />);
    fireEvent.click(screen.getByRole("button", { name: "Gmail integration" }));
    const save = await screen.findByRole("button", { name: "Save mailbox pairing" });
    expect(save).toBeDisabled();
    fireEvent.click(screen.getByRole("button", { name: "Pause current receiver" }));
    await waitFor(() => expect(save).toBeEnabled());
    fireEvent.click(save);
    fireEvent.click(await screen.findByRole("button", { name: "Enable email commands" }));
    expect(await screen.findByText("Email commands are enabled.")).toBeVisible();
    expect(api).toHaveBeenCalledWith(commands, { method: "POST", body: JSON.stringify({ op: "configure", owner: owner.id, mailbox: sender.id }) });
  });
});
