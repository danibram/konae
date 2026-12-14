import { autocompletion } from "@codemirror/autocomplete";
import { defaultKeymap, history, historyKeymap } from "@codemirror/commands";
import { sql, SQLite } from "@codemirror/lang-sql";
import { HighlightStyle, syntaxHighlighting } from "@codemirror/language";
import { tags } from "@lezer/highlight";
import { Compartment, EditorState } from "@codemirror/state";
import { EditorView, keymap, lineNumbers } from "@codemirror/view";
import { useEffect, useRef } from "react";

const sqliteColors = syntaxHighlighting(HighlightStyle.define([
  {tag: tags.keyword, color: "var(--ds-keyword)", fontWeight: "600"},
  {tag: tags.string, color: "var(--ds-code-string)"},
  {tag: tags.number, color: "var(--ds-code-number)"},
  {tag: tags.comment, color: "var(--ds-muted)", fontStyle: "italic"},
  {tag: tags.special(tags.string), color: "var(--ds-info)"},
]));

type Props = {
  value: string;
  schema: Record<string, string[]>;
  onChange: (value: string) => void;
  onExecute: () => void;
  onSelection: (sql: string) => void;
};

export function SqlEditor({ value, schema, onChange, onExecute, onSelection }: Props) {
  const language = useRef(new Compartment());
  const containerRef = useRef<HTMLDivElement>(null);
  const viewRef = useRef<EditorView | null>(null);
  const onChangeRef = useRef(onChange);
  const onExecuteRef = useRef(onExecute);
  onChangeRef.current = onChange;
  onExecuteRef.current = onExecute;

  useEffect(() => {
    if (!containerRef.current) return;
    onSelection("");
    const view = new EditorView({
      parent: containerRef.current,
      state: EditorState.create({
        doc: value,
        extensions: [
          lineNumbers(),
          history(),
          language.current.of(sql({schema, dialect: SQLite})),
          sqliteColors,
          EditorView.contentAttributes.of({ "aria-label": "SQL statement" }),
          autocompletion(),
          keymap.of([
            { key: "Mod-Enter", run: () => { onExecuteRef.current(); return true; } },
            ...defaultKeymap,
            ...historyKeymap,
          ]),
          EditorView.lineWrapping,
          EditorView.updateListener.of((update) => {
            if (update.selectionSet || update.docChanged) {
              const {from, to} = update.state.selection.main;
              onSelection(update.state.sliceDoc(from, to));
            }
            if (update.docChanged) onChangeRef.current(update.state.doc.toString());
          }),
          EditorView.theme({
            "&": { height: "100%", backgroundColor: "var(--ds-surface)", color: "var(--ds-text)", fontSize: "13px" },
            ".cm-content": { caretColor: "var(--ds-brand)", fontFamily: "var(--db-mono)", padding: "12px 0" },
            ".cm-line": { padding: "0 10px" },
            ".cm-gutters": { backgroundColor: "var(--ds-canvas)", color: "var(--ds-muted)", borderRight: "1px solid var(--ds-line)" },
            ".cm-activeLine, .cm-activeLineGutter": { backgroundColor: "var(--ds-subtle)" },
            ".cm-selectionBackground, &.cm-focused .cm-selectionBackground": { backgroundColor: "var(--ds-selection) !important" },
            ".cm-cursor": { borderLeftColor: "var(--ds-brand)" },
            ".cm-tooltip": { backgroundColor: "var(--ds-surface)", color: "var(--ds-text)", border: "1px solid var(--ds-border)", borderRadius: "var(--ds-radius-sm)" },
            ".cm-tooltip-autocomplete ul li[aria-selected]": { backgroundColor: "var(--ds-accent)", color: "var(--ds-on-accent)" },
          })] }) });
    viewRef.current = view;
    return () => { view.destroy(); viewRef.current = null; };
  }, []);

  useEffect(() => {
    viewRef.current?.dispatch({effects: language.current.reconfigure(sql({schema, dialect: SQLite}))});
  }, [schema]);

  useEffect(() => {
    const view = viewRef.current;
    if (!view || view.state.doc.toString() === value) return;
    view.dispatch({ changes: { from: 0, to: view.state.doc.length, insert: value } });
  }, [value]);

  return <div ref={containerRef} className="sql-editor" aria-label="SQL editor" />;
}
