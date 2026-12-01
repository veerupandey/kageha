import { execFile } from "node:child_process";
import { createHash } from "node:crypto";
import { fileURLToPath } from "node:url";
import { marked } from "marked";
import { wantsSource } from "./phone-text.mjs";

const filename = fileURLToPath(import.meta.url);
const graphemes = new Intl.Segmenter(undefined, {granularity:"grapheme"});
const emoji = /^\p{RGI_Emoji}$/v;

const sketchSymbols = new Map([["🍵","♨"], ["☕","♨"], ["🎁","▣"]]);
const sketchGraphemes = line => Array.from(graphemes.segment(line), ({segment}) => segment);

function png(source, kind = "mermaid") {
  return new Promise((resolve, reject) => {
    const child = execFile(process.execPath, ["--max-old-space-size=128", filename, kind], {
      timeout: 6000, maxBuffer: 8 * 1024 * 1024, encoding: "buffer",
    }, (error, stdout) => error ? reject(error) : resolve(stdout));
    child.stdin.on("error", reject);
    child.stdin.end(source);
  });
}

function isSketch(token) {
  if (token.type !== "code" || !/^(?:ascii|plain|plaintext|text|txt)?$/i.test(token.lang || "")) return false;
  const lines = token.text.split("\n");
  return lines.filter(line => /[\u2500-\u257f]/.test(line)).length >= 3 &&
    /[┌┐└┘╔╗╚╝╭╮╯╰]/.test(token.text);
}

function imageFile(name, bytes) {
  return {ref:"diagrams/" + name, name, mime:"image/png", bytes,
    hash:createHash("sha256").update(bytes).digest("hex")};
}

function unboxedSketch(text) {
  const caption = /^[ \t]*(?:\*\*)?Caption(?:\*\*)?:[ \t]*(?:\*\*)?/im.exec(text);
  const body = caption ? text.slice(0,caption.index) : text;
  const lines = body.trim().split("\n").filter(line => !/^[ \t]*(?:\x60{3,}|~{3,})(?:text|ascii|plain|plaintext|txt)?[ \t]*$/i.test(line));
  // Distinguish adjacent marks, boxes and connectors from prose bullets.
  const hasDrawing = lines.some(line =>
    /(?:[●○◉◯■□▪▫◆◇▰▱█▓░⬤⬛⬜]\s*){2,}|[┌┐└┘╔╗╚╝╭╮╯╰─═]{2,}|\+[-=]{2,}\+|(?:--+>|<--+|[→←↓↑])\s*(?:\[|\(|\S.+)/u.test(line));
  if (!hasDrawing) return null;
  return {
    drawing: lines.join("\n"),
    caption: caption && text.slice(caption.index+caption[0].length).trim(),
  };
}

export async function phoneDiagrams(text = "", request = "", {unboxed = false} = {}) {
  if (typeof text !== "string") return { text: "", files: [] };
  if (wantsSource(request) || (!unboxed && !/[`~]{3}|[┌┐└┘╔╗╚╝╭╮╯╰]/.test(text))) return { text, files: [] };
  const sourceText = text.replace(/\r\n?/g, "\n");
  const tokens = marked.lexer(sourceText);
  const files = [];
  const chunks = [];
  const sketches = tokens.filter(isSketch).slice(0, 8);
  let sketchesRendered = false;
  if (sketches.length) {
    try {
      const sources = sketches.map(token => token.text);
      if (Buffer.byteLength(sources.join("")) > 20000) throw Error("Sketches too large");
      files.push(imageFile("sketches.png", await png(JSON.stringify(sources), "sketches")));
      sketchesRendered = true;
    } catch {
      // Fall back to the intact text sketch if the preview cannot be drawn.
    }
  }
  let count = 0;
  let scan = 0;
  let end = 0;
  for (const token of tokens) {
    const offset = sourceText.indexOf(token.raw, scan);
    if (offset < 0) continue;
    scan = offset + token.raw.length;
    const sketch = sketchesRendered ? sketches.indexOf(token) : -1;
    if (sketch >= 0) {
      chunks.push(sourceText.slice(end, offset).replace(/(?:^|\n)[ \t]*(?:[*_]{1,2}|#{1,6}\s+)?Sketch:?[*_]*[ \t]*\n+$/i, "\n\n"));
      const icons = [...new Set(sketchGraphemes(token.text).filter(value => emoji.test(value)))].slice(0, 6);
      const caption = "Sketch " + (sketch + 1) + " is in the attached image.";
      chunks.push(caption + (icons.length ? " " + icons.join(" ") : "") + "\n\n");
      end = scan;
      continue;
    }
    if (token.type !== "code" || token.lang?.trim().toLowerCase() !== "mermaid") continue;
    chunks.push(sourceText.slice(end, offset));
    end = scan;
    const source = token.text.trim();
    const index = ++count;
    try {
      if (index > 4 || Buffer.byteLength(source) > 16000) throw Error("Diagram too large");
      const bytes = await png(source);
      const name = "diagram-" + index + ".png";
      files.push(imageFile(name, bytes));
    } catch {
      chunks.push("I couldn’t preview diagram " + index + " here. Its source is in your desk.");
    }
  }
  if (unboxed && !files.length) {
    const sketch = unboxedSketch(sourceText);
    if (sketch && Buffer.byteLength(sketch.drawing) <= 20000) {
      try {
        const bytes = await png(JSON.stringify([sketch.drawing]), "sketches");
        return {text:sketch.caption || "Here’s the picture.",files:[imageFile("picture.png",bytes)]};
      } catch {
        // Let the delivery layer report that the requested image is missing.
      }
    }
  }
  if (!end) return { text, files: [] };
  chunks.push(sourceText.slice(end));
  const caption = chunks.join("").replace(/\n{3,}/g, "\n\n").trim();
  return { text: caption || (files.length === 1 ? "Here’s the diagram." : "Here are the diagrams."), files };
}

function alignFrame(lines) {
  const top = /^([┌╔╭])([─═]+)([┐╗╮]) *$/.exec(lines[0]);
  const bottom = /^([└╚╰])([─═]+)([┘╝╯]) *$/.exec(lines.at(-1));
  if (!top || !bottom) return lines;
  const rows = lines.slice(1, -1).map(line => /^([│║])(.*?)([│║]) *$/.exec(line));
  if (rows.some(row => !row)) return lines;
  const content = rows.map(row => row[2].trimEnd());
  const width = Math.max(top[2].length, bottom[2].length, ...content.map(text => [...text].length));
  const edge = frame => frame[1] + frame[2][0].repeat(width) + frame[3];
  return [edge(top), ...rows.map((row, i) =>
    row[1] + content[i] + " ".repeat(width - [...content[i]].length) + row[3],
  ), edge(bottom)];
}

function sketchSvg(sources) {
  // Most SVG renderers cannot shape color emoji fonts. Keep the rest of the
  // line in the monospace font and reserve two cells for each diagram symbol.
  const boxes = sources.map(source => alignFrame(source.split("\n").map(line =>
    sketchGraphemes(line.replaceAll("\t", "    ")).map(value =>
      emoji.test(value) ? (sketchSymbols.get(value) || "◇") + " " : value,
    ).join(""),
  )));
  const rows = boxes.reduce((total, box) => total + box.length, 0);
  const columns = Math.max(...boxes.flat().map(line => [...line].length));
  if (!rows || rows > 220 || !columns || columns > 100) throw Error("Sketch dimensions exceed the preview");
  const width = Math.max(210, columns * 10 + 44);
  const height = rows * 20 + boxes.length * 62 + 16;
  const escape = value => value.replace(/[&<>]/g, char => ({ "&":"&amp;", "<":"&lt;", ">":"&gt;" }[char]));
  const font = process.platform === "darwin" ? "Menlo" : "DejaVu Sans Mono";
  const body = [];
  let y = 16;
  for (const [index, box] of boxes.entries()) {
    const card = box.length * 20 + 46;
    body.push(`<rect x="8" y="${y}" width="${width-16}" height="${card}" rx="10" fill="#f4f7f5"/>`);
    body.push(`<text x="22" y="${y+24}" font-family="sans-serif" font-size="13" fill="#36584b">Sketch ${index+1}</text>`);
    body.push(`<g font-family="${font}" font-size="16" fill="#152d26" xml:space="preserve">`);
    for (const [line, text] of box.entries()) body.push(`<text x="22" y="${y+47+line*20}">${escape(text)}</text>`);
    body.push("</g>");
    y += card + 16;
  }
  return `<svg xmlns="http://www.w3.org/2000/svg" width="${width}" height="${height}" viewBox="0 0 ${width} ${height}">${body.join("")}</svg>`;
}

async function renderMermaid(source, Resvg) {
  const { renderMermaidSVG } = await import("beautiful-mermaid");
  if (!/^(?:flowchart|graph|sequenceDiagram|classDiagram|stateDiagram(?:-v2)?|erDiagram|xychart(?:-beta)?)\b/i.test(source)) throw Error("Unsupported diagram");
  const palette = { bg: "#ffffff", fg: "#152d38", _text: "#152d38", "_text-sec": "#314b55",
    "_node-fill": "#e6f3ef", "_node-stroke": "#347267", _arrow: "#235b51", _line: "#397366",
    "_group-fill": "#f4f8f7", "_group-hdr": "#d4e8e2", "_inner-stroke": "#b2cac3" };
  const font = process.platform === "darwin" ? "Arial" : "DejaVu Sans";
  const svg = renderMermaidSVG(source, { font, padding: 20 })
    .replace(/<style>[\s\S]*?<\/style>/g, "")
    .replace(/var\(--([\w-]+)\)/g, (_, key) => palette[key] || palette.fg);
  if (/<(?:image|foreignObject|script)\b|(?:href\s*=\s*["']|url\(\s*["']?)(?!#)/i.test(svg)) throw Error("Unsupported external content");
  const dimensions = /viewBox="0 0 ([\d.]+) ([\d.]+)"/.exec(svg);
  if (!dimensions) throw Error("Missing dimensions");
  const longest = Math.max(Number(dimensions[1]), Number(dimensions[2]));
  if (!(longest > 0 && longest < 20000)) throw Error("Diagram too large");
  const image = new Resvg(svg, { background: "white", font: {defaultFontFamily: font},
    fitTo: { mode: "zoom", value: Math.min(3, 3000 / longest) } });
  return image.render().asPng();
}

if (process.argv[1] === filename) {
  const { Resvg } = await import("@resvg/resvg-js");
  const chunks = [];
  for await (const chunk of process.stdin) chunks.push(chunk);
  const source = Buffer.concat(chunks).toString().trim();
  if (process.argv[2] === "sketches") {
    const svg = sketchSvg(JSON.parse(source));
    const image = new Resvg(svg, {background:"white", fitTo:{mode:"zoom",value:1.5}});
    process.stdout.write(image.render().asPng());
  } else {
    process.stdout.write(await renderMermaid(source, Resvg));
  }
}
