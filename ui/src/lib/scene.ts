import type { SceneMarker } from "../api";

export type Segment = { kind: "scene"; text: string } | { kind: "speech"; text: string };

/**
 * A whole line wrapped in the corpus's scene marker is scene description; every other
 * line is speech. Consecutive speech lines stay together (they may be one Markdown
 * paragraph). Only whole lines count: a marker inside a sentence is just text.
 */
export function splitScene(text: string, marker: SceneMarker): Segment[] {
  const out: Segment[] = [];
  let speech: string[] = [];
  const flush = () => {
    const joined = speech.join("\n").replace(/^\n+|\n+$/g, "");
    if (joined.trim()) out.push({ kind: "speech", text: joined });
    speech = [];
  };
  for (const line of text.split(/\r?\n/)) {
    const inner = sceneInner(line.trim(), marker);
    if (inner === null) {
      speech.push(line);
    } else {
      flush();
      out.push({ kind: "scene", text: inner });
    }
  }
  flush();
  return out;
}

/** The inside of a scene line, or `null` when the line is not one. */
function sceneInner(line: string, { open, close }: SceneMarker): string | null {
  if (!open || !close) return null;
  if (line.length <= open.length + close.length) return null;
  if (!line.startsWith(open) || !line.endsWith(close)) return null;
  const inner = line.slice(open.length, line.length - close.length);
  // `**bold**` with the default `*` marker is emphasis, not a scene line; likewise a
  // doubled custom marker.
  if (inner.startsWith(open) || inner.endsWith(close)) return null;
  if (!inner.trim()) return null;
  return inner.trim();
}

/** The speech of a message without its scene lines: what read-aloud would say. */
export function speechOnly(text: string, marker: SceneMarker): string {
  return withoutCites(
    splitScene(text, marker)
      .filter((s) => s.kind === "speech")
      .map((s) => s.text)
      .join("\n"),
  );
}

/**
 * Text without its `[#id]` citation marks (one id, or a comma-separated list in one
 * bracket, each item optionally prefixed by `#`). The marks tell the engine which passages a
 * reply drew on; the reader sees those as the message's sources, not inside the speech.
 */
export function withoutCites(text: string): string {
  return text.replace(/[ \t]*\[#[^\]\s,]{1,128}(?:\s*,\s*#?[^\]\s,]{1,128})*\]/g, "").replace(/[ \t]+$/gm, "");
}

export type Block = { kind: "scene"; text: string } | { kind: "speech"; text: string; first: boolean };

/**
 * What a reply shows: scene lines, and each blank-line-separated paragraph of speech as
 * its own block. `first` marks the opening paragraph of a run of speech, the one that
 * carries the author label. Citation marks are stripped here, so a closing line holding
 * only marks leaves no block. A mark still being typed at the end is held back.
 */
export function blocks(text: string, marker: SceneMarker): Block[] {
  const out: Block[] = [];
  for (const seg of splitScene(text.replace(/\[#[^\]]*$/, ""), marker)) {
    if (seg.kind === "scene") {
      out.push(seg);
      continue;
    }
    let first = true;
    for (const para of withoutCites(seg.text).split(/\n[ \t]*\n/)) {
      const body = para.replace(/^\s*\n+|\s+$/g, "");
      if (!body.trim()) continue;
      out.push({ kind: "speech", text: body, first });
      first = false;
    }
  }
  return out;
}

/** One bubble: a paragraph of speech with the scene lines that lead into or close it. */
export interface Bubble {
  before: string[];
  text: string | null;
  after: string[];
}

/**
 * The bubbles of a reply: one per speech paragraph, scene lines folded into the bubble
 * they lead into. Scene lines after the last paragraph close it; a reply of scene lines
 * only is one bubble with no speech.
 */
export function bubbles(text: string, marker: SceneMarker): Bubble[] {
  const out: Bubble[] = [];
  let pending: string[] = [];
  for (const b of blocks(text, marker)) {
    if (b.kind === "scene") {
      pending.push(b.text);
    } else {
      out.push({ before: pending, text: b.text, after: [] });
      pending = [];
    }
  }
  if (pending.length) {
    if (out.length) out[out.length - 1].after = pending;
    else out.push({ before: pending, text: null, after: [] });
  }
  return out;
}

/** A message with no text to show and no picture draws no bubble at all. */
export function isBlank(m: { text: string; attachment?: unknown; picture_lost: boolean; service?: boolean }, marker: SceneMarker): boolean {
  return !m.service && !m.attachment && !m.picture_lost && bubbles(m.text, marker).length === 0;
}
