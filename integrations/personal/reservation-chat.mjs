import { chromium } from "playwright-core";
import { chatLink, clean } from "./reservation-mail.mjs";

const details = ".p-reservation-details__reservation__content";
const chat = ".p-reservation-chat";
const nameKey = (name) => clean(name).toLowerCase().split(/\s+/).sort().join(" ");

export async function readTranscript(page) {
  const header = page.locator(details);
  const panel = page.locator(chat);
  await panel.locator(".postItem .postText").first().waitFor({ timeout: 10000 });
  const vendor = clean(await header.locator("h3").innerText());
  const summary = clean(await header.locator("p").innerText());
  const parsed =
    /^([A-Za-z]+, [A-Za-z]+ \d{1,2}, \d{4}) at (\d{1,2}:\d{2} [AP]M) Table for (\d+) (?:people|person)$/i.exec(
      summary,
    );
  if (!parsed) throw Error("Unrecognized reservation header");
  const posts = await panel.locator(".postItem").evaluateAll((items) =>
    items.map((item) => ({
      author: item.querySelector(".infos strong")?.innerText.trim(),
      at: item.querySelector(".date")?.innerText.replace(/\s+/g, " ").trim(),
      text: item.querySelector(".postText")?.innerText.replace(/\s+/g, " ").trim(),
    })),
  );
  if (posts.some((p) => !p.author || !p.text || !p.at)) throw Error("Unrecognized conversation");
  return { vendor, date: parsed[1], clock: parsed[2], guests: Number(parsed[3]), posts };
}

export function addedPosts(before, after) {
  // Compare as a multiset. TouchBistro can insert a post between older system entries.
  const key = (p) => JSON.stringify([p.author, p.at, p.text]);
  const counts = new Map();
  for (const p of before) counts.set(key(p), (counts.get(key(p)) || 0) + 1);
  const added = [];
  for (const p of after) {
    const n = counts.get(key(p)) || 0;
    if (n) counts.set(key(p), n - 1);
    else added.push(p);
  }
  if ([...counts.values()].some(Boolean)) return null;
  return added;
}

export const sameName = (a, b) => nameKey(a) === nameKey(b);

// The vendor rewrites equivalent percent escapes with history.replaceState after loading.
function sameThread(actual, link) {
  return (
    !!chatLink(actual) &&
    new URL(actual).searchParams.get("data") === new URL(link).searchParams.get("data")
  );
}

export async function withVendorChat(link, config, operation, signal) {
  if (!chatLink(link)) throw Error("Invalid restaurant chat");
  signal?.throwIfAborted();
  const browser = await chromium.launch({
    executablePath:
      config.chromium ||
      (process.platform === "darwin"
        ? "/Applications/Google Chrome.app/Contents/MacOS/Google Chrome"
        : "/usr/bin/chromium"),
    headless: true,
    chromiumSandbox: true,
  });
  const abort = () => { void browser.close().catch(() => {}); };
  signal?.addEventListener("abort", abort, {once:true});
  try {
    signal?.throwIfAborted();
    const context = await browser.newContext({ acceptDownloads: false, serviceWorkers: "block" });
    const page = await context.newPage();
    page.setDefaultTimeout(10000);
    await context.route("**/*", (route) => {
      const request = route.request();
      if (
        request.isNavigationRequest() &&
        (request.frame() !== page.mainFrame() || !sameThread(request.url(), link))
      )
        return route.abort();
      return route.continue();
    });
    await page.goto(link, { waitUntil: "domcontentloaded", timeout: 18000 });
    return await useChatPage(page, link, operation);
  } finally {
    signal?.removeEventListener("abort", abort);
    await browser.close();
  }
}

// Both the real transport and the browser fixture use this exact adapter.
export function useChatPage(page, link, operation) {
  function bound() {
    if (!sameThread(page.url(), link)) throw Error("Restaurant chat changed");
  }
  return operation({
    async read() {
      bound();
      const view = await readTranscript(page);
      bound();
      return view;
    },
    async send(message, reserve) {
      bound();
      const panel = page.locator(chat);
      const editor = panel.getByRole("textbox", { name: "Click here to reply", exact: true });
      await editor.fill(message);
      const send = panel.getByRole("link", { name: "Send", exact: true });
      await send.click({ trial: true });
      bound();
      // Reserve the single dispatch immediately before the only mutating click.
      if (!(await reserve())) return;
      bound();
      if ((await editor.inputValue()) !== message) throw Error("Restaurant chat draft changed");
      await send.click({ timeout: 3500 });
    },
  });
}
