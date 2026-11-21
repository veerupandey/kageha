# Creative tool repositories

## Sketches, illustration, and effects

| Repository | Use when | On-demand route |
| --- | --- | --- |
| [Rough.js](https://github.com/rough-stuff/rough) | You need hand-drawn shapes for a storyboard, diagram, or whiteboard. | Install the `roughjs` npm package in the project and draw to SVG or Canvas. |
| [line-art-animation](https://github.com/JDhruv14/line-art-animation) | You need animated ink characters, walking or riding motion, or an interactive illustrated scene. | Use the repository root for `skill_preview` if workflow guidance is needed. For implementation, copy the relevant TypeScript modules from `lib/` at the selected revision. Upstream example and capture scripts use Node.js 22.18 or newer. |
| [Sakuga VFX](https://github.com/finktheartist/sakuga-vfx) | You need anime-style smoke, bursts, or other effects tied to web UI interactions. | Select the matching web component and its imports from the upstream source. Check the upstream usage for the component before adapting it to the project. |

## Programmatic animation and video

| Repository | Use when | On-demand route |
| --- | --- | --- |
| [HyperFrames](https://github.com/heygen-com/hyperframes) | You need an editable HTML/CSS/JS intro, social clip, caption layout, or motion graphic rendered to MP4. | Install the `hyperframes` npm package in the task project. Use Node.js 22+, Chrome and FFmpeg for local rendering. The local CLI provides `doctor`, `lint`, `check`, and `render -o <file>`. [CLI reference](https://github.com/heygen-com/hyperframes/blob/main/docs/packages/cli.mdx) |
| [Remotion](https://github.com/remotion-dev/remotion) | You need a reusable, parameterized React video template or an existing React composition. | Reuse the project's pinned versions or install `remotion` and `@remotion/cli` at matching versions. Run `remotion render` with the project's entry point and composition ID. Check the applicable Remotion license. [License](https://github.com/remotion-dev/remotion/blob/main/LICENSE.md) |
| [Motion Canvas](https://github.com/motion-canvas/motion-canvas) | You need TypeScript-controlled 2D animation, especially animated diagrams or technical explainers. | Start a project with the official Motion Canvas scaffold and use its FFmpeg exporter when delivering video. [Quickstart](https://motioncanvas.io/docs/quickstart/) · [Video export](https://motioncanvas.io/docs/rendering/video/) |

## Web 3D and scene authoring

| Repository | Use when | On-demand route |
| --- | --- | --- |
| [Three.js](https://github.com/mrdoob/three.js) | You need an interactive browser scene, 3D product view, or reusable 3D shot. | Install the `three` npm package. Check rendering in the target browser, including GPU or headless-browser support when capturing frames. |
| [Blender MCP](https://github.com/ahujasid/mcp-for-blender) | You need to manipulate a real Blender scene with models, materials, cameras, or lighting. | The upstream route uses Blender with its add-on and the `mcp-for-blender` server via `uvx`. Discover the configured connection first. Use a supported Blender workflow if the server or add-on is unavailable. |

## Editing, restoration, and export

| Repository | Use when | On-demand route |
| --- | --- | --- |
| [FFmpeg](https://github.com/FFmpeg/FFmpeg) | You need to trim, stitch, reframe, mix audio, encode, or inspect a video. | Check for `ffmpeg` and `ffprobe` first. Use an upstream-linked build for the execution host if either is missing. [Downloads](https://ffmpeg.org/download.html) · [ffprobe docs](https://ffmpeg.org/ffprobe.html) |
| [Scarlet](https://github.com/Forward-Future/scarlet) | You need a transcript-driven dialogue cut with a reviewable timeline and captions. | Look for the supported desktop build or a configured Scarlet MCP server. Upstream documents `pnpm mcp` for source checkouts and a headless Docker option. Check which transcription and model providers the configured instance uses. |
| [video-use](https://github.com/browser-use/video-use) | You have raw talking-head clips and need transcript-based cuts, captions, or overlay timing. | Preview the root skill for guidance. Fetch the same revision into a task-local checkout for `helpers/`, which the root skill import omits. The upstream workflow needs Python, FFmpeg, and an authorized ElevenLabs Scribe credential for transcription. [Setup](https://github.com/browser-use/video-use/blob/main/install.md) |
| [Real-ESRGAN](https://github.com/xinntao/Real-ESRGAN) | A low-resolution still or clip needs restoration or upscaling. | Use the upstream Python/PyTorch inference scripts with the appropriate model weights. Check acceleration and memory before a full clip. Upstream also links NCNN/Vulkan builds for stills. Compare a short sample for artifacts and temporal consistency first. |

## Design guidance and review

| Repository | Use when | On-demand route |
| --- | --- | --- |
| [Meng To Skills](https://github.com/MengTo/Skills) | You need a specific playbook for illustration, interface design, motion, 3D, or editing. | Pick the matching `agent-skills/<category>/<skill>` directory and preview that one package. Check its own dependencies and required resources. |
| [Impeccable](https://github.com/pbakaus/impeccable) | You need a targeted web design critique for layout, typography, motion, or visual consistency. | Preview [the Impeccable skill directory](https://github.com/pbakaus/impeccable/tree/main/.agent/skills/impeccable). Review any engine download and its runtime needs before using checks that depend on it. |
| [Hallmark](https://github.com/Nutlope/hallmark) | You need to choose a visual direction for a web experience or review a rendered interface. | Preview [the Hallmark skill directory](https://github.com/Nutlope/hallmark/tree/main/skills/hallmark). Its browser-based workflow needs access to a running page for layout and interaction checks. |

## Example combinations

- Illustrated explainer → Rough.js or line-art-animation → HyperFrames → FFmpeg and `ffprobe`.
- Repeatable React video series → Remotion → FFmpeg and `ffprobe`.
- Talking-head edit → Scarlet or video-use → FFmpeg for delivery versions.
- Interactive 3D product demo → Three.js, with Blender MCP if the scene needs Blender authoring.
