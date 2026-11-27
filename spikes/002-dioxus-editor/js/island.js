// CodeMirror 6 island. All logic lives in Rust; this only mounts the editor and relays
// document changes out and remote changes in (offsets are UTF-16 code units, as CM uses).
import { EditorState, Annotation } from "@codemirror/state";
import { EditorView, keymap } from "@codemirror/view";
import { defaultKeymap, history, historyKeymap } from "@codemirror/commands";
import { markdown } from "@codemirror/lang-markdown";

const remote = Annotation.define();
let view = null;

window.l15cm = {
  mount(el, text, onChange) {
    if (view) view.destroy();
    view = new EditorView({
      parent: el,
      state: EditorState.create({
        doc: text,
        extensions: [
          history(),
          keymap.of([...defaultKeymap, ...historyKeymap]),
          markdown(),
          EditorView.lineWrapping,
          EditorView.updateListener.of((u) => {
            if (!u.docChanged || u.transactions.every((t) => t.annotation(remote))) return;
            const ch = [];
            u.changes.iterChanges((fa, ta, fb, _tb, ins) =>
              ch.push({ pos: fb, del: ta - fa, ins: ins.toString() }));
            onChange(ch);
          }),
        ],
      }),
    });
    return view;
  },
  remote(pos, del, ins) {
    view.dispatch({ changes: { from: pos, to: pos + del, insert: ins }, annotations: remote.of(true) });
  },
  setHead(n) { view.focus(); view.dispatch({ selection: { anchor: n } }); },
  head() { return view.state.selection.main.head; },
  type(s) { view.dispatch(view.state.replaceSelection(s)); }, // for the latency harness
  text() { return view.state.doc.toString(); },
};
