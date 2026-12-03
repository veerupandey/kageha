---
name: web_browse
description: Read public web pages and select an interactive browser for pages that need sign-in, form input, or JavaScript.
---

# Web browsing

Use `web_fetch` for known public URLs and `web_search` when you need to find those URLs. For interactive pages, read `browser-interaction` with `skill_read` when available. Use the tools advertised for the current turn.

Follow the selected browser. Use an authorized connected integration when it covers a requested account read and the user has left the surface open. If the user selected an existing signed-in Mac window, verify the page in that exact window. If no browser is selected for an interactive public task, use a private managed tab.

Use observed controls, verify the resulting page state, and recover an uncertain action from its original receipt. Preserve a pending sign-in handoff on its original tab. Show generated local HTML through the Files preview.
