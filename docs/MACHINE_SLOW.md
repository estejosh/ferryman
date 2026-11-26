# A slow machine: finding, capping and naming the cause

Three pieces, so a remote caller gets an answer in time and a machine does not run itself out of memory.

## `ferry find <text>`

A search over the ferry root by file name and by the text of files up to 256 KB. It never enters `target/`, `node_modules/`, `.git/`, `.cache/`, `__pycache__/`, `.venv/` or `.gradle/` (counted, not walked), and never follows a symlink. It stops after 1.5 seconds or `--limit` hits (default 50) and says so when it stopped early. Narrow the text, or raise `--limit`, to go further.

It has no index yet. On a root with tens of thousands of channel files it will stop at the time budget before covering everything; that is the honest answer, not a silent partial one. An index of the fleet files (directives, knowledge, agents, channel metadata) is the next step if that matters.

## The worker's parallel cap

`max_parallel` says how many orders may run at once. A worker now also caps that by free memory: at 2048 MB per order (`governor::MEMORY_PER_ORDER_MB`), 5 GB free runs two at once even if four are asked for. The worker logs the cut. It never goes below one, and an unreadable memory figure does not cut anything. Commit (not just free RAM) is not counted yet.

## `ferry machine why-slow`

Reads CPU, memory and the process table once, about a second, and names the causes that stand out: CPU at or above 80% with the top users, memory at or above 85% with the largest holders, and any program with three or more copies running, with the copies that have run for over an hour counted separately. It changes and stops nothing.

MCP: admin tool set also has `ferry_find {text}`, same search, 8 hits.
