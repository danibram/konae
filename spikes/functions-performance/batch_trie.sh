#!/bin/bash
cd /private/tmp/konae-fn-measure-run
for s in "wasm trie-wasm-1 19112 split-trie" "deno trie-deno-1 19113 split-trie" "wasm base-wasm-1 19114 split" "wasm trie-wasm-2 19115 split-trie" "deno trie-deno-2 19116 split-trie" "deno base-deno-1 19117 split" "wasm trie-wasm-3 19118 split-trie" "deno trie-deno-3 19119 split-trie"; do
  set -- $s
  curl -s -o /dev/null -m 1 http://127.0.0.1:$3/ && { echo "port $3 busy"; continue; }
  echo "## $2 $(date +%T) $(uptime | sed 's/.*load/load/')"
  ./session_v.sh $1 $2 $3 $4 2>&1 | grep -v "^kernel pid"
done
echo BATCH DONE $(date +%T)
