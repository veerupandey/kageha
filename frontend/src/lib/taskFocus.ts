import type { ChatMessage, PendingApproval } from "../api/types";
import { resolveAskHumanMessageId } from "./askHumanApproval";

export function focusTaskElement(element: HTMLElement | null | undefined, block: ScrollLogicalPosition = "nearest") {
  if (!element) return false;
  element.focus({ preventScroll: true });
  element.scrollIntoView?.({ block });
  return true;
}

export function focusTaskRequest(messages: ChatMessage[], pending: PendingApproval, sessionId: string) {
  const banner = document.getElementById("thread-approval");
  if (banner?.firstElementChild) return focusTaskElement(banner);
  const askId = resolveAskHumanMessageId(messages, pending, sessionId);
  const inline = askId && [...document.querySelectorAll<HTMLElement>("[data-ask-human-message]")]
    .find(element => element.dataset.askHumanMessage === askId);
  return focusTaskElement(inline || null);
}


export function focusSavedTaskFiles() {
  if (!focusTaskElement(document.getElementById("task-review-details"))) {
    document.getElementById("task-review-action")?.click();
  }
}

/** Saved response text remains readable while file access goes through its recorded versions. */
export function savedTaskResponseHtml(html: string) {
  if (!html || typeof document === "undefined") return html;
  const template = document.createElement("template");
  template.innerHTML = html;
  const isSessionFile = (value: string | null) => /^\/api\/sessions\/[^/]+\/files\//.test(value || "");
  for (const link of template.content.querySelectorAll<HTMLAnchorElement>("a")) {
    if (link.hasAttribute("data-artifact") || isSessionFile(link.getAttribute("href"))) {
      link.href = "#task-review-action";
      link.removeAttribute("data-artifact");
      link.setAttribute("data-saved-task-file", "");
    }
  }
  for (const media of template.content.querySelectorAll("img,video,audio,source")) {
    if (isSessionFile(media.getAttribute("src"))) {
      if (media.closest("[data-saved-task-file]")) {
        media.replaceWith(document.createTextNode(media.getAttribute("alt") || "Open saved file"));
        continue;
      }
      const link = document.createElement("a");
      link.href = "#task-review-action";
      link.setAttribute("data-saved-task-file", "");
      link.textContent = media.getAttribute("alt") || "Open saved file";
      media.replaceWith(link);
    }
  }
  return template.innerHTML;
}
