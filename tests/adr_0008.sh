set -eu
f=docs/adr/0008-durable-workflow-runtime.md
test -f "$f"
for t in 'transaction' 'File::lock' 'torn tail' 'rusqlite' 'switch trigger' 'receipt' 'advisory' 'HIVE-030' 'journal.jsonl'; do
  grep -qi -- "$t" "$f"
done
grep -q '0008' docs/adr/0004-*.md
