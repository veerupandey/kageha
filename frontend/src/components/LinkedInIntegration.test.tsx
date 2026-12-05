import "@testing-library/jest-dom/vitest";
import { fireEvent, render, screen, waitFor } from "@testing-library/react";
import { beforeEach, describe, expect, it, vi } from "vitest";
import { LinkedInIntegration } from "./LinkedInIntegration";
import { api } from "../api/client";

vi.mock("../api/client", () => ({ api: vi.fn() }));
const base = "/api/integrations/linkedin";
const empty = { connected: false, configured: false, name: "", email: "", needs_verification: false, agents: [] as string[], pending: false, authorization_error: "", redirect_uri: "" };
let connection = { ...empty };
beforeEach(() => {
  connection = { ...empty };
  vi.mocked(api).mockReset();
  vi.mocked(api).mockImplementation(async (path, opts) => {
    if (path === "/api/agents") return { agents: [{ id: "main", name: "Main Agent" }] } as never;
    if (path === base && opts?.method === "DELETE") return empty as never;
    if (path === base) return connection as never;
    if (path === base + "/setup") return { client_id: "", secret_configured: false, redirect_uri: "", source: "environment", configured: false } as never;
    if (path === base + "/access") return { ...connection, ...JSON.parse(opts?.body as string) } as never;
    if (path === base + "/connect") return { authorization_url: "https://www.linkedin.com/oauth/v2/authorization?state=test" } as never;
    if (path === base + "/cancel") return connection as never;
    throw new Error("Unexpected route");
  });
});

describe("LinkedIn integration", () => {
  it("shows setup guidance when LinkedIn OAuth is not configured", async () => {
    render(<LinkedInIntegration />);
    fireEvent.click(screen.getByRole("button", { name: /^LinkedIn / }));
    expect(await screen.findByText("LinkedIn sign-in needs setup")).toBeInTheDocument();
    expect(screen.queryByRole("button", { name: "Connect with LinkedIn" })).not.toBeInTheDocument();
  });

  it("provides a fallback sign-in link when popups are blocked and allows cancellation", async () => {
    connection = { ...empty, configured: true };
    const popup = vi.spyOn(window, "open").mockReturnValue(null);
    render(<LinkedInIntegration />);
    fireEvent.click(screen.getByRole("button", { name: /^LinkedIn / }));
    fireEvent.click(await screen.findByRole("button", { name: "Connect with LinkedIn" }));
    expect(await screen.findByRole("link", { name: "Open LinkedIn sign-in" })).toHaveAttribute("href", "https://www.linkedin.com/oauth/v2/authorization?state=test");
    fireEvent.click(screen.getByRole("button", { name: "Cancel sign-in" }));
    await waitFor(() => expect(screen.queryByText("Finish connecting on LinkedIn")).not.toBeInTheDocument());
    expect(api).toHaveBeenCalledWith(base + "/cancel", { method: "POST" });
    popup.mockRestore();
  });

  it("saves agent assignments and disconnects", async () => {
    connection = { ...empty, connected: true, configured: true, email: "reader@example.com" };
    render(<LinkedInIntegration />);
    fireEvent.click(screen.getByRole("button", { name: /^LinkedIn / }));
    fireEvent.click(await screen.findByLabelText("Main Agent"));
    fireEvent.click(screen.getByRole("button", { name: "Save LinkedIn access" }));
    await screen.findByText(/LinkedIn access saved/);
    expect(api).toHaveBeenCalledWith(base + "/access", { method: "PUT", body: JSON.stringify({ agents: ["main"], expected_agents: [] }) });
    fireEvent.click(screen.getByRole("button", { name: "Disconnect LinkedIn" }));
    await screen.findByText(/LinkedIn disconnected from Kageha/);
    expect(screen.queryByText("reader@example.com")).not.toBeInTheDocument();
  });

  it("shows connection errors without claiming success", async () => {
    vi.mocked(api).mockRejectedValue(new Error("Unavailable"));
    render(<LinkedInIntegration />);
    fireEvent.click(screen.getByRole("button", { name: /^LinkedIn / }));
    expect(await screen.findByRole("alert")).toHaveTextContent("Unavailable");
  });
  it("marks expired access for reconnect and keeps disconnect available", async () => {
    connection = { ...empty, configured: true, needs_verification: true };
    render(<LinkedInIntegration />);
    fireEvent.click(screen.getByRole("button", { name: /^LinkedIn integration/ }));
    expect(await screen.findByText(/access needs verification/)).toBeInTheDocument();
    expect(screen.getByRole("button", { name: "Connect with LinkedIn" })).toBeEnabled();
    expect(screen.getByRole("button", { name: "Disconnect LinkedIn" })).toBeEnabled();
    expect(screen.getByRole("button", { name: "Check LinkedIn connection" })).toBeDisabled();
  });

  it("loads a native profile connection without requesting unsupported settings", async () => {
    connection = { ...empty, configured: true, connected: true, name: "Fixture profile" };
    render(<LinkedInIntegration />);
    fireEvent.click(screen.getByRole("button", { name: "LinkedIn integration" }));
    expect(await screen.findByText("Fixture profile")).toBeInTheDocument();
    expect(screen.queryByText("Review text posts")).not.toBeInTheDocument();
    expect(vi.mocked(api).mock.calls.every(([path]) => [base, base + "/setup", "/api/agents"].includes(path))).toBe(true);
  });
});
