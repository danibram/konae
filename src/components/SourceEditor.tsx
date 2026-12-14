import { IndentDecrease, IndentIncrease, KeyboardOff, Pencil } from "lucide-react";
import { useLayoutEffect, useRef, useState, type RefObject } from "react";

export type SourcePosition = {
  start: number;
  end: number;
  direction: HTMLTextAreaElement["selectionDirection"];
  top: number;
  left: number;
};

type Props = {
  path: string;
  source: string;
  lines: number;
  visible: boolean;
  compact: boolean;
  positions: Map<string, SourcePosition>;
  editorRef: RefObject<HTMLTextAreaElement | null>;
  onChange: (value: string) => void;
};

export function SourceEditor({ path, source, lines, visible, compact, positions, editorRef, onChange }: Props) {
  const gutter = useRef<HTMLDivElement>(null);
  const escapeTab = useRef(false);
  const [caret, setCaret] = useState(0);

  const remember = (field: HTMLTextAreaElement) => {
    if (!field.clientHeight) return;
    const { selectionStart: start, selectionEnd: end, selectionDirection: direction, scrollTop: top, scrollLeft: left } = field;
    positions.set(path, { start, end, direction, top, left });
    setCaret(direction === "backward" ? start : end);
    if (gutter.current && gutter.current.scrollTop !== top) gutter.current.scrollTop = top;
  };

  useLayoutEffect(() => {
    const field = editorRef.current;
    if (!visible || !field) return;
    const saved = positions.get(path);
    field.setSelectionRange(saved?.start ?? 0, saved?.end ?? 0, saved?.direction);
    field.scrollTop = saved?.top ?? 0;
    field.scrollLeft = saved?.left ?? 0;
    remember(field);
  }, [path, positions, visible, editorRef]);

  useLayoutEffect(() => {
    const field = editorRef.current;
    if (!field || !visible || !compact) return;
    const revealCaret = () => {
      if (document.activeElement !== field) return;
      const row = gutter.current?.querySelector(".current");
      if (!row) return;
      const bounds = row.getBoundingClientRect();
      const area = field.getBoundingClientRect();
      if (bounds.top < area.top || bounds.bottom > area.bottom) {
        field.scrollTop += bounds.top - area.top - (area.height - bounds.height) / 2;
      }
    };
    const observer = new ResizeObserver(revealCaret);
    observer.observe(field);
    field.addEventListener("focus", revealCaret);
    return () => {
      observer.disconnect();
      field.removeEventListener("focus", revealCaret);
    };
  }, [compact, visible, editorRef]);

  const insert = (text: string, close = "") => {
    const field = editorRef.current!;
    const { selectionStart: start, selectionEnd: end, value } = field;
    field.focus({ preventScroll: true });
    if (text === "outdent") {
      const first = value.slice(0, start).lastIndexOf("\n") + 1;
      const spaces = value.slice(first, first + 2).match(/^ {1,2}|^\t/)?.[0];
      if (!spaces) return;
      field.setRangeText("", first, first + spaces.length, "preserve");
    } else {
      const selected = close ? value.slice(start, end) : "";
      field.setRangeText(text + selected + close, start, end);
      field.setSelectionRange(start + text.length, start + text.length + selected.length);
    }
    onChange(field.value);
    remember(field);
  };

  const prefix = source.slice(0, caret);
  const line = prefix.split("\n").length;
  const column = prefix.length - prefix.lastIndexOf("\n");

  return <>
    <div className="code-area">
      <div className="line-numbers" aria-hidden="true" ref={gutter}>
        {Array.from({ length: lines }, (_, index) => <span key={index} className={index + 1 === line ? "current" : undefined}>{index + 1}</span>)}
      </div>
      <textarea
        ref={editorRef}
        value={source}
        onChange={(event) => {
          remember(event.currentTarget);
          onChange(event.currentTarget.value);
        }}
        onKeyDown={(event) => {
          const escaped = escapeTab.current;
          escapeTab.current = event.key === "Escape";
          if (escaped || event.key !== "Tab" || event.metaKey || event.ctrlKey || event.altKey) return;
          event.preventDefault();
          insert(event.shiftKey ? "outdent" : "  ");
        }}
        aria-describedby="code-editor-keys"
        onScroll={(event) => remember(event.currentTarget)}
        onSelect={(event) => remember(event.currentTarget)}
        onBlur={(event) => remember(event.currentTarget)}
        spellCheck={false}
        autoCapitalize="off"
        autoCorrect="off"
        autoComplete="off"
        wrap="off"
        aria-label={path + " code editor"}
      />
    </div>
    <p id="code-editor-keys" className="editor-keys">Tab inserts two spaces. Press Escape, then Tab, to leave the editor.</p>
    {compact && <div className="source-tools">
      <button type="button" className="resume-source" onClick={() => editorRef.current?.focus({ preventScroll: true })}>
        <span>Ln {line}, Col {column}</span><Pencil size={14} /> Edit
      </button>
      <div role="group" aria-label="Code shortcuts" onPointerDown={(event) => event.preventDefault()}>
        <button type="button" aria-label="Outdent" onClick={() => insert("outdent")}><IndentDecrease size={17} /></button>
        <button type="button" aria-label="Indent" onClick={() => insert("  ")}><IndentIncrease size={17} /></button>
        {["()", "[]", "{}", '""', ";"].map((pair) =>
          <button type="button" key={pair} onClick={() => insert(pair[0], pair[1])}>{pair}</button>
        )}
        <button type="button" aria-label="Close keyboard" onClick={() => editorRef.current?.blur()}><KeyboardOff size={17} /></button>
      </div>
    </div>}
  </>;
}
