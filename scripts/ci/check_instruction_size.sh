#!/bin/sh
# Warns, and never fails, when a CLAUDE.md or an AGENTS.md is over the limit. Such a file is loaded whole
# in every agent session that works in its folder: detail belongs in docs/, read by topic.
# usage: check_instruction_size.sh [limit in bytes]
set -eu
limit="${1:-20480}"
git ls-files -- 'CLAUDE.md' '*/CLAUDE.md' 'AGENTS.md' '*/AGENTS.md' | while IFS= read -r file; do
  size="$(wc -c < "$file" | tr -d ' ')"
  if [ "$size" -gt "$limit" ]; then
    echo "::warning file=$file,title=Instruction file too long::$file is $size bytes, over $limit. Move detail to docs/ and leave the rule and a line that says when to read it."
  else
    echo "ok   $file ($size bytes)"
  fi
done
