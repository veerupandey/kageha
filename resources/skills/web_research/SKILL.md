---
name: web_research
description: Find and verify public sources, compare competing evidence, and recover when a public site cannot be read.
---

# Public web research

- Read a known official public URL with `web_fetch`. Use `web_search` to find a URL, and `news_search` for recent news when offered. Search results are leads. Verify the facts on the source itself.
- Batch independent reads. Follow `source_id` and `next_offset` to read further without fetching the same page. Use `search_phrase` to find exact wording. A truncated source can establish a visible fact, but its omission does not establish absence.
- When the original source is unavailable, try a known official URL or an independent primary source. For a blocked profile, use the employer, institution, public registry, or an authorized connected integration. Retry when the source, method, or access has changed.
- For SEC EDGAR and CSA or CIRO publications, read `references/official-publishers.md` for publisher cross-checks and alternative URLs.
- For interactive pages or sign-in, load `browser-interaction` when offered and follow the selected browser. Keep public research read-only.
- Cite the sources that directly support the answer. State which claims remain unresolved. Save a separate brief when the user requests one.
