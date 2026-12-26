// The co-editing editor (docs/design/web-coediting.md §11): a CodeMirror 6
// view bound to the document's `content` text by y-codemirror.next, with
// Yjs undo (which only undoes this person's own edits) instead of
// CodeMirror's history, and the Markdown language.
//
// The app's Content-Security-Policy (`style-src 'self'`) refuses inline
// styles, which shapes two things here. CodeMirror injects its styles as a
// `<style>` element into a document but as constructed style sheets into a
// shadow root, so the editor lives in a shadow root and its own styles are
// a CodeMirror theme. And remote cursors and selections are drawn here
// rather than by y-codemirror.next's `yRemoteSelections`, which colors them
// through inline `style` attributes: the server picks each person's color
// from a fixed palette (vulcan-app::collab::awareness), so a class per
// palette entry colors them instead.

import { defaultKeymap, indentWithTab } from "@codemirror/commands";
import { markdown } from "@codemirror/lang-markdown";
import { Compartment, EditorState, RangeSet, type Extension, type Range } from "@codemirror/state";
import {
  Decoration,
  EditorView,
  keymap,
  ViewPlugin,
  WidgetType,
  type DecorationSet,
  type ViewUpdate,
} from "@codemirror/view";
import { yCollab, yRemoteSelections, yRemoteSelectionsTheme, yUndoManagerKeymap } from "y-codemirror.next";
import type { Awareness } from "y-protocols/awareness";
import * as Y from "yjs";

/** The server's presence palette, in its order; `peerClass` names a class per entry. */
export const PALETTE = [
  "#e6194b",
  "#3cb44b",
  "#4363d8",
  "#f58231",
  "#911eb4",
  "#46a5a5",
  "#f032e6",
  "#6b8e23",
  "#c47a00",
  "#008080",
  "#9a6324",
  "#800000",
];

/** WCAG relative luminance of a `#rrggbb` color. */
function luminance(color: string): number {
  const [r, g, b] = [1, 3, 5].map((at) => {
    const channel = parseInt(color.slice(at, at + 2), 16) / 255;
    return channel <= 0.04045 ? channel / 12.92 : ((channel + 0.055) / 1.055) ** 2.4;
  }) as [number, number, number];
  return 0.2126 * r + 0.7152 * g + 0.0722 * b;
}

/** Black or white, whichever reads better on `color` (name labels on the palette). */
export function labelColor(color: string): string {
  const light = luminance(color);
  return (light + 0.05) / 0.05 >= 1.05 / (light + 0.05) ? "#000000" : "#ffffff";
}

/** The class that colors a peer drawn in `color` (`peer-x` for a color off the palette). */
export function peerClass(color: unknown): string {
  const index = typeof color === "string" ? PALETTE.indexOf(color.toLowerCase()) : -1;
  return index < 0 ? "peer-x" : `peer-${index}`;
}

interface PeerState {
  user?: { name?: string; color?: string };
  cursor?: { anchor: unknown; head: unknown } | null;
}

class CaretWidget extends WidgetType {
  constructor(
    readonly name: string,
    readonly peer: string,
  ) {
    super();
  }
  toDOM(): HTMLElement {
    const caret = document.createElement("span");
    caret.className = `cm-peer-caret ${this.peer}`;
    caret.setAttribute("aria-hidden", "true");
    const label = document.createElement("span");
    label.className = "cm-peer-name";
    label.textContent = this.name;
    caret.append("⁠", label, "⁠");
    return caret;
  }
  eq(other: CaretWidget): boolean {
    return other.name === this.name && other.peer === this.peer;
  }
  ignoreEvent(): boolean {
    return true;
  }
}

/** Publishes this person's selection and draws everyone else's, by class. */
function peerSelections(ytext: Y.Text, awareness: Awareness): Extension {
  return ViewPlugin.fromClass(
    class {
      decorations: DecorationSet = RangeSet.empty;
      private readonly listener: (changes: { added: number[]; updated: number[]; removed: number[] }) => void;

      constructor(readonly view: EditorView) {
        this.listener = ({ added, updated, removed }) => {
          if ([...added, ...updated, ...removed].some((id) => id !== awareness.clientID)) {
            // Redraw on the next frame, outside the awareness callback.
            queueMicrotask(() => {
              if (this.view.dom.isConnected) this.view.dispatch({});
            });
          }
        };
        awareness.on("change", this.listener);
      }

      destroy(): void {
        awareness.off("change", this.listener);
      }

      update(update: ViewUpdate): void {
        this.publish(update);
        this.decorations = this.draw(update.view);
      }

      private publish(update: ViewUpdate): void {
        const local = awareness.getLocalState() as PeerState | null;
        if (local === null) return;
        const focused = update.view.hasFocus && update.view.dom.ownerDocument.hasFocus();
        if (!focused) return;
        const selection = update.state.selection.main;
        const anchor = Y.createRelativePositionFromTypeIndex(ytext, selection.anchor);
        const head = Y.createRelativePositionFromTypeIndex(ytext, selection.head);
        const current = local.cursor;
        if (
          current &&
          Y.compareRelativePositions(Y.createRelativePositionFromJSON(current.anchor), anchor) &&
          Y.compareRelativePositions(Y.createRelativePositionFromJSON(current.head), head)
        ) {
          return;
        }
        awareness.setLocalStateField("cursor", { anchor, head });
      }

      private draw(view: EditorView): DecorationSet {
        const doc = ytext.doc;
        if (!doc) return RangeSet.empty;
        const ranges: Range<Decoration>[] = [];
        const length = view.state.doc.length;
        awareness.getStates().forEach((raw, client) => {
          if (client === awareness.clientID) return;
          const state = raw as PeerState;
          const cursor = state.cursor;
          if (!cursor || cursor.anchor == null || cursor.head == null) return;
          const anchor = Y.createAbsolutePositionFromRelativePosition(
            Y.createRelativePositionFromJSON(cursor.anchor),
            doc,
          );
          const head = Y.createAbsolutePositionFromRelativePosition(
            Y.createRelativePositionFromJSON(cursor.head),
            doc,
          );
          if (!anchor || !head || anchor.type !== ytext || head.type !== ytext) return;
          const peer = peerClass(state.user?.color);
          const from = Math.min(anchor.index, head.index, length);
          const to = Math.min(Math.max(anchor.index, head.index), length);
          if (from < to) ranges.push(Decoration.mark({ class: `cm-peer-selection ${peer}` }).range(from, to));
          ranges.push(
            Decoration.widget({
              side: head.index > anchor.index ? -1 : 1,
              widget: new CaretWidget(state.user?.name ?? "?", peer),
            }).range(Math.min(head.index, length)),
          );
        });
        return Decoration.set(ranges, true);
      }
    },
    { decorations: (plugin) => plugin.decorations },
  );
}

/** The editor's styles: the app's tokens (custom properties cross the shadow root) and peer colors by class. */
const theme = EditorView.theme({
  "&": {
    minHeight: "60vh",
    color: "var(--fg)",
    backgroundColor: "var(--bg-raised)",
    fontSize: "0.95rem",
  },
  "&.cm-focused": { outline: "2px solid var(--focus)" },
  ".cm-scroller": { fontFamily: "var(--font-mono)", lineHeight: "1.55" },
  ".cm-content": { padding: "12px", caretColor: "var(--fg)" },
  ".cm-cursor, .cm-dropCursor": { borderLeftColor: "var(--fg)" },
  "&.cm-focused > .cm-scroller > .cm-selectionLayer .cm-selectionBackground, .cm-selectionBackground, ::selection":
    { backgroundColor: "var(--selected)" },
  ".cm-peer-caret": {
    position: "relative",
    margin: "0 -1px",
    borderLeft: "2px solid var(--peer)",
  },
  ".cm-peer-name": {
    position: "absolute",
    top: "-1.3em",
    left: "-2px",
    padding: "0 4px",
    borderRadius: "3px 3px 3px 0",
    backgroundColor: "var(--peer)",
    color: "var(--peer-label)",
    fontSize: "0.75em",
    lineHeight: "1.3",
    whiteSpace: "nowrap",
    pointerEvents: "none",
    userSelect: "none",
  },
  ".cm-tooltip": {
    border: "1px solid var(--line)",
    backgroundColor: "var(--bg-raised)",
    color: "var(--fg)",
  },
  ".cm-tooltip-autocomplete > ul > li[aria-selected]": {
    backgroundColor: "var(--selected)",
    color: "var(--fg)",
  },
  ".cm-completionDetail": { color: "var(--muted)", marginLeft: "0.75em" },
  ".cm-peer-selection": { backgroundColor: "color-mix(in srgb, var(--peer) 25%, transparent)" },
  ".peer-x": { "--peer": "#30bced", "--peer-label": labelColor("#30bced") },
  ...Object.fromEntries(
    PALETTE.map((color, index) => [`.peer-${index}`, { "--peer": color, "--peer-label": labelColor(color) }]),
  ),
});

export interface Editor {
  view: EditorView;
  setReadOnly(readOnly: boolean): void;
  destroy(): void;
}

/** Mounts an editor for `ytext` in a shadow root of `host`, sharing selections through `awareness`. */
export function createEditor(
  host: HTMLElement,
  ytext: Y.Text,
  awareness: Awareness,
  options: { readOnly: boolean; label: string; extensions?: Extension[] },
): Editor {
  const undoManager = new Y.UndoManager(ytext);
  const access = new Compartment();
  const accessFor = (readOnly: boolean) => [EditorState.readOnly.of(readOnly), EditorView.editable.of(!readOnly)];
  // y-codemirror.next's own selection drawing is left out (see above).
  const collab = (yCollab(ytext, awareness, { undoManager }) as Extension[]).filter(
    (extension) => extension !== yRemoteSelections && extension !== yRemoteSelectionsTheme,
  );
  const root = host.shadowRoot ?? host.attachShadow({ mode: "open" });
  const parent = document.createElement("div");
  root.replaceChildren(parent);
  const view = new EditorView({
    root,
    parent,
    state: EditorState.create({
      doc: ytext.toString(),
      extensions: [
        collab,
        peerSelections(ytext, awareness),
        keymap.of([...yUndoManagerKeymap, ...defaultKeymap, indentWithTab]),
        markdown(),
        theme,
        EditorView.lineWrapping,
        access.of(accessFor(options.readOnly)),
        EditorView.contentAttributes.of({ "aria-label": options.label, "aria-multiline": "true" }),
        options.extensions ?? [],
      ],
    }),
  });
  return {
    view,
    setReadOnly(readOnly) {
      view.dispatch({ effects: access.reconfigure(accessFor(readOnly)) });
    },
    destroy() {
      view.destroy();
      undoManager.destroy();
    },
  };
}
