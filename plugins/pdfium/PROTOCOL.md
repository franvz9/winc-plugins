# PDFium integration examples

Each line pairs a method's JSON parameters with its result after the arrow.
Notifications have parameters only. Request IDs and Content-Length framing are omitted.
The byte counts demonstrate the fields. Winc supplies real local leases, even for SSH files.

## Opening

```text
winc/initialize {"protocol":1,"locale":"en-US","capabilities":{"documentView":{"version":1,"formats":["rgbaFile","rgbaBase64"],"features":["text","links","annotations"]}}}
winc/pageOpened {"page":"pdf","tab":42,"path":"/work/report.pdf","remote":null}
winc/render {"page":"pdf","tab":42,"nodes":[{"type":"documentView","id":"output","version":1,"formats":["rgbaFile","rgbaBase64"],"features":["text","links","annotations"],"maxTileRequests":1,"tools":[{"kind":"select"},{"kind":"pen","color":"#2563eb","width":2},{"kind":"highlighter","color":"#facc15","width":14,"opacity":0.4},{"kind":"line","color":"#dc2626","width":2},{"kind":"arrow","color":"#dc2626","width":2},{"kind":"rectangle","color":"#dc2626","width":2},{"kind":"ellipse","color":"#dc2626","width":2},{"kind":"text","color":"#111827","fontSize":14},{"kind":"eraser"}]}]}
winc/setDirty {"page":"pdf","tab":42,"dirty":false,"version":0}
winc/viewLayout {"view":9,"snapshot":23,"page":"pdf","tab":42,"id":"output","input":{"kind":"file","path":"/work/report.pdf","remote":null,"content":{"token":61,"path":"/stage/input","remote":null,"bytes":8412}}} → {"pages":[{"width":612,"height":792}],"features":["text","links","annotations"],"version":0,"readOnly":false,"canUndo":false,"canRedo":false}
```

## Tiles and layers

```text
winc/viewTile {"view":9,"snapshot":23,"index":0,"size":[1224,1584],"rect":[0,0,512,512],"scale":2,"devicePixelRatio":2,"format":"rgbaFile","target":{"token":78,"path":"/stage/tile","remote":null}} → {"token":78,"bytes":1048576}
winc/viewTile {"view":9,"snapshot":23,"index":0,"size":[1224,1584],"rect":[0,0,1,1],"scale":2,"devicePixelRatio":2,"format":"rgbaBase64"} → {"data":"/////w=="}
winc/viewLayer {"view":9,"snapshot":23,"index":0,"kind":"text","start":0,"geometry":false} → {"start":0,"text":"fi","next":null}
winc/viewLayer {"view":9,"snapshot":23,"index":0,"kind":"text","start":0,"geometry":true} → {"start":0,"text":"fi","runs":[{"start":0,"end":2,"line":0,"level":0,"direction":"ltr","quad":[10,10,20,10,20,24,10,24],"clusters":[[2,[10,10,20,10,20,24,10,24]]]}],"links":[{"start":0,"end":2,"quad":[10,10,20,10,20,24,10,24],"target":{"kind":"url","url":"https://example.org/"}}],"next":null}
$/cancelRequest {"id":101}
```

Internal targets use `{"kind":"page","index":0,"x":10,"y":20}`. A non-null
`next` is the following scalar or object offset. No OCR text gives an empty string.

## Edits and saving

```text
winc/viewEdit {"view":9,"snapshot":23,"version":0,"sequence":1,"operation":{"kind":"add","index":0,"object":{"kind":"pen","color":"#2563eb","opacity":1,"width":2,"points":[[20,20,null],[30,40,0.5]]}}} → {"sequence":1,"version":1,"dirty":true,"canUndo":true,"canRedo":false,"changes":[{"index":0,"remove":[],"put":[{"id":"a1234567890abcdef1234567890abcdef","kind":"pen","color":"#2563eb","opacity":1,"width":2,"points":[[20,20,null],[30,40,0.5]]}]}]}
winc/setDirty {"page":"pdf","tab":42,"dirty":true,"version":1}
winc/viewLayer {"view":9,"snapshot":23,"index":0,"version":1,"kind":"objects","start":0} → {"version":1,"objects":[{"id":"a1234567890abcdef1234567890abcdef","kind":"pen","color":"#2563eb","opacity":1,"width":2,"points":[[20,20,null],[30,40,0.5]]}],"next":null}
winc/save {"page":"pdf","tab":42,"view":9,"snapshot":23,"version":1,"path":"/work/report.pdf","remote":null,"saveToken":"opaque","output":{"token":90,"path":"/stage/save","remote":null,"maxBytes":268435456}} → {"version":1,"token":90,"bytes":9201}
winc/saveFinished {"page":"pdf","tab":42,"version":1,"token":90,"saved":true}
winc/setDirty {"page":"pdf","tab":42,"dirty":false,"version":1}
winc/viewEdit {"view":9,"snapshot":23,"version":1,"sequence":2,"operation":{"kind":"undo"}} → {"sequence":2,"version":2,"dirty":true,"canUndo":false,"canRedo":true,"invalidate":[0]}
winc/pageMoved {"page":"pdf","tab":42,"path":"/work/moved.pdf","remote":null}
winc/revert {"page":"pdf","tab":42,"view":9,"snapshot":26,"version":2,"content":{"token":92,"path":"/stage/fresh","remote":null,"bytes":9201}} → {"pages":[{"width":612,"height":792}],"features":["text","links","annotations"],"version":3,"readOnly":false,"canUndo":false,"canRedo":false}
winc/releaseView {"view":9,"snapshot":23}
winc/releaseView {"view":9}
winc/pageClosed {"page":"pdf","tab":42}
winc/exit {}
```

Additional operation examples use the same edit envelope. Large changes and
undo or redo return `invalidate`. A failed confirmation sets `saved` to false.

```json
[
  {"kind":"move","index":0,"ids":["a1234567890abcdef1234567890abcdef"],"dx":2,"dy":-1},
  {"kind":"remove","index":0,"ids":["a1234567890abcdef1234567890abcdef"]},
  {"kind":"replace","index":0,"id":"a1234567890abcdef1234567890abcdef","object":{"kind":"text","rect":[20,20,100,40],"text":"检查 Winc。","fontSize":14,"color":"#111827","opacity":1}},
  {"kind":"redo"}
]
```

Highlighter shares pen geometry. Ellipse and rectangle use `"rect":[20,20,100,40]`
with `width`, `color` and `opacity`. Arrows and plain lines have distinct kinds.

```json
[
  {"kind":"arrow","from":[20,20],"to":[30,40],"color":"#dc2626","width":2,"opacity":1},
  {"kind":"line","from":[20,20],"to":[30,40],"color":"#dc2626","width":2,"opacity":1}
]
```

Text layer offsets count Unicode scalars. A chunk ends on a cluster boundary.
Upright vertical columns can advance top to bottom (`ttb`). Text box captions
belong to the objects layer. The PDF stores their Unicode contents and a stamp
appearance with an embedded subset for non-ASCII text.

## Save and release

`winc/save` requires the existing string `saveToken` and a staged `output`.
The plugin writes only to `output.path`, subject to `output.maxBytes`, and returns
the version, `output.token` and actual byte count. Winc publishes the file.
Any `winc/writeFile` during a save must echo `saveToken`. This plugin makes no
such calls. Only a matching `winc/saveFinished` with `saved: true` confirms the
saved history position. Edits made since that version remain dirty.

`winc/releaseView` with a snapshot releases only that snapshot. A stale snapshot
does not affect its replacement. Omitting the snapshot releases the entire view.
The plugin increments the version after a successful revert. Winc has yet to
confirm that version rule.
