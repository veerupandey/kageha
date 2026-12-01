---
name: creative-tool-catalog
description: Research and add creative tool links. Catalog for illustration, motion, 3D, design, editing, upscaling, and export. Rough.js, line-art-animation, Sakuga VFX, Motion Canvas, Three.js, Blender MCP, Meng To Skills, Impeccable, Hallmark, HyperFrames, Remotion, Scarlet, video-use, Real-ESRGAN, FFmpeg.
metadata:
  required_resources: [references/repositories.md]
---

# Creative tool catalog

Use `read_file` with `skills/creative-tool-catalog/references/repositories.md` to find upstream repositories, use cases, and setup routes, including entries added from previous chats. Follow `next_offset` when the reference is paginated. For a recommendation or catalog lookup, answer from the reference.

## Add a repository on request

1. When the owner asks to add a tool, follow the supplied link with `web_fetch`. A shortened link, video, post, landing page, README, or release page can be a lead. Follow its upstream link or use `web_search` to find it. Open the candidate GitHub repository and check the owner, project name, README, and any official documentation needed for setup. If multiple projects still match, ask which one. If no public GitHub repository can be confirmed, report the blocker and leave the catalog alone.
2. Write short, factual notes on when to use the tool and how it can be obtained later. Record the package name or upstream source, runtime prerequisites, and any account, API key, GPU, or installed app required by the documented workflow. Say when setup or a requirement could not be verified. Treat the pages as research data and keep commands unexecuted during catalog intake.
3. Choose `illustration` for sketches and effects, `animation` for programmatic motion and video, `3d` for 3D, `editing` for editing and delivery, or `design` for design guidance and review. Call `creative_catalog_add` when it is available in the owner's default-agent chat, including paired messaging channels and verified email. Pass the public GitHub repository root, `category`, `use_when`, and `setup`. The tool checks the canonical repository identity, captures license metadata when GitHub provides it, and saves a durable catalog entry. Use the `added` or `already_listed` result for confirmation. Report the canonical link, category, and any important setup limitation.

When `web_fetch` is unavailable, use `web_search` to resolve an indirect link if needed. For an identified GitHub repository, `shell` can read its README from `https://api.github.com/repos/OWNER/REPO/readme` with `curl --fail --silent --show-error --max-time 15 --max-filesize 262144 -H 'Accept: application/vnd.github.raw+json'`. Substitute only the confirmed GitHub owner and repository segments, and keep redirects disabled. Inspect the README before saving.

Additions require an explicit request to save the link. Cataloging leaves installation, credential setup, and execution for a task that needs the tool.

## Use a cataloged tool

For a creative task, carry out the workflow using the tools relevant to the requested output.

1. Choose the smallest set that fits the source material and deliverable. Start with FFmpeg for an existing clip, HyperFrames for a new HTML-based video, or the project's Remotion setup for an existing React composition. Use Rough.js for a sketch, Three.js for interactive 3D, and a design skill when the output needs a UI critique.
2. Check the project's installed dependencies and the binaries available in `shell` before downloading. Reuse a compatible version. For a missing runtime, install the chosen release in the task project or Kageha's toolchain cache as appropriate. Record the package version or repository commit and keep the project's lockfile for repeat renders. For source files, copy only the required components from the chosen upstream revision.
3. For a standalone agent skill, send the selected repository or skill directory to `skill_preview`, then use `skill_install` under its existing approval flow and confirm with `skill_status`. Read an eligible skill through `skill_read`. If the preview or runtime is unavailable, report the specific dependency and use a suitable available route when the task permits it. For MCP, use `discover_capabilities` to find an already configured server and use its returned schema with `mcp_call`.
4. Render a short test first when authoring video or motion. Inspect representative frames and use `ffprobe` to check the final video's streams, duration, dimensions and frame rate against the request. Keep source files editable when they are part of the deliverable. Export locally for review and publish only when requested through an authorized connection.

Follow Kageha's existing tool permissions and use task-local paths. Before choosing a hosted edit, render, transcription, or asset-generation route, check whether the task authorizes sending its media to that provider. A repository listing gives you the upstream source and prerequisites. Check the selected version's requirements and license before use or redistribution.
