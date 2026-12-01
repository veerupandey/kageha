import "@testing-library/jest-dom/vitest";
import { cleanup, fireEvent, render, screen, waitFor } from "@testing-library/react";
import { afterEach, expect, it, vi } from "vitest";
import { App } from "../personal/main";

const token = "00000000-0000-4000-8000-000000000001";
const brief = "Remake the approved holiday matcha preview using the original motion reference.";
const desk = { errands: [], preferences: [], muted: false, monitoring: false, line: "+16045550100" };
const openReference = () => history.replaceState(null, "", "/personal/#reference=" + token);
const waiting = () => Response.json({ state: "waiting", request: brief });

afterEach(() => {
  cleanup();
  history.replaceState(null, "", "/");
  vi.unstubAllGlobals();
});

it("uploads one video for the exact request and returns the owner to iMessage", async () => {
  openReference();
  let postUpload!: (result: Response) => void;
  const upload = new Promise<Response>(resolve => { postUpload = resolve; });
  const fetch = vi.fn(async (url: string, init: RequestInit) => {
    const body = JSON.parse(String(init.body));
    if (url === "/api/personal/desk" && body.op === "list") return Response.json(desk);
    if (url === "/api/personal/desk" && body.op === "reference_status") {
      expect(body).toEqual({ op: "reference_status", token });
      return waiting();
    }
    if (url === "/api/personal/reference-upload") {
      expect(init.credentials).toBe("same-origin");
      expect(body).toEqual({ token, name: "Approved reference.MOV", mime: "video/quicktime", data: "AQID" });
      return upload;
    }
    throw Error("Unexpected request " + url);
  });
  vi.stubGlobal("fetch", fetch);
  render(<App />);
  expect(await screen.findByText(brief)).toBeVisible();
  const picker = screen.getByLabelText("Reference video");
  expect(picker).toHaveAttribute("accept", expect.stringContaining(".webm"));
  const button = screen.getByRole("button", { name: "Upload video" });
  expect(button).toBeDisabled();
  fireEvent.change(picker, { target: { files: [new File([new Uint8Array([1, 2, 3])], "Approved reference.MOV")] } });
  expect(button).toBeEnabled();
  fireEvent.click(button);
  expect(await screen.findByText("Uploading video…")).toBeVisible();
  await waitFor(() => expect(fetch.mock.calls.filter(([url]) => url === "/api/personal/reference-upload")).toHaveLength(1));
  expect(button).toBeDisabled();
  postUpload(Response.json({ received: true }));
  expect(await screen.findByText(/Video received\. Kageha will continue/)).toBeVisible();
  expect(screen.queryByLabelText("Reference video")).not.toBeInTheDocument();
  expect(screen.getByRole("link", { name: "Open iMessage" })).toHaveAttribute("href", "sms:" + desk.line);
});

it("keeps the upload link through phone verification and validates the selected file", async () => {
  openReference();
  let authenticated = false;
  const calls: string[] = [];
  const fetch = vi.fn(async (url: string, init: RequestInit) => {
    const body = JSON.parse(String(init.body));
    if (url === "/api/personal/start") return Response.json({ challenge: "fixture-challenge" });
    if (url === "/api/personal/verify") {
      expect(body).toEqual({ challenge: "fixture-challenge", code: "136792" });
      authenticated = true;
      return Response.json({ verified: true });
    }
    if (url === "/api/personal/desk" && body.op === "list") {
      return authenticated ? Response.json(desk) : Response.json({ error: "Sign in" }, { status: 403 });
    }
    if (url === "/api/personal/desk" && body.op === "reference_status") {
      expect(authenticated).toBe(true);
      calls.push(body.token);
      return waiting();
    }
    throw Error("Unexpected request " + url);
  });
  vi.stubGlobal("fetch", fetch);
  render(<App />);
  fireEvent.change(await screen.findByLabelText("Phone number"), { target: { value: "+16045550101" } });
  expect(calls).toEqual([]);
  fireEvent.click(screen.getByRole("button", { name: "Continue" }));
  fireEvent.change(await screen.findByLabelText("Verification code"), { target: { value: "136792" } });
  fireEvent.click(screen.getByRole("button", { name: "Verify and open desk" }));
  const picker = await screen.findByLabelText("Reference video");
  expect(calls).toEqual([token]);
  expect(location.hash).toBe("#reference=" + token);
  const wrongFormat = new File(["anything"], "reference.pdf", { type: "application/pdf" });
  fireEvent.change(picker, { target: { files: [wrongFormat] } });
  expect(screen.getByRole("alert")).toHaveTextContent("Choose an MP4, MOV, M4V or WebM video.");
  const large = new File(["anything"], "reference.mp4");
  Object.defineProperty(large, "size", { value: 16 * 1024 * 1024 + 1 });
  fireEvent.change(picker, { target: { files: [large] } });
  expect(screen.getByRole("alert")).toHaveTextContent("Choose a video no larger than 16 MiB.");
  expect(screen.getByRole("button", { name: "Upload video" })).toBeDisabled();
});

it("shows a received or unavailable link without another upload option", async () => {
  openReference();
  const stale = "2c447ed2-2b41-4a20-b7f0-dcbc8ea738e7";
  const fetch = vi.fn(async (_url: string, init: RequestInit) => {
    const body = JSON.parse(String(init.body));
    if (body.op === "list") return Response.json(desk);
    if (body.op === "reference_status" && body.token === token) return Response.json({ state: "received", request: brief });
    if (body.op === "reference_status" && body.token === stale) return Response.json({}, { status: 409 });
    throw Error("Unexpected request " + body.op);
  });
  vi.stubGlobal("fetch", fetch);
  render(<App />);
  expect(await screen.findByText(/Video received\. Kageha will continue/)).toBeVisible();
  expect(screen.queryByRole("button", { name: "Upload video" })).not.toBeInTheDocument();
  history.replaceState(null, "", "/personal/#reference=" + stale);
  fireEvent(window, new HashChangeEvent("hashchange"));
  expect(await screen.findByText(/This upload link is no longer available/)).toBeVisible();
  expect(screen.queryByLabelText("Reference video")).not.toBeInTheDocument();
  expect(screen.queryByText(brief)).not.toBeInTheDocument();
});
