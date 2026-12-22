"""Writes legal-it/catalog.json at build time: the bundled mcp-legal-it's own local tools and the dated tables each
rests on, so the app's page never shows a calculator this version does not have, and needs no Python to be drawn.

    python -I -B scripts/python/legal_it_catalog.py <resources>/legal-it <version>
"""
import asyncio
import json
import os
import runpy
import sys

root, version = os.path.abspath(sys.argv[1]), sys.argv[2]
runpy.run_path(os.path.join(root, "main.py"), run_name="legal_it_paths")  # the paths only, nothing is started

from mcp_legal_it.server import mcp  # noqa: E402
from mcp_legal_it.table_bindings import TOOL_TABLES  # noqa: E402
from mcp_legal_it.tool_annotations import ONLINE_SOURCES, PREVIGENTE, WRITES_FILES  # noqa: E402


def dates(table):
    with open(os.path.join(root, "mcp_legal_it", "data", f"{table}.json"), encoding="utf-8") as file:
        vintage = json.load(file).get("_vintage") or {}
    return {"updated": vintage.get("aggiornato_al"), "until": vintage.get("copre_fino_a")}


names = sorted(tool.name for tool in asyncio.run(mcp.local_provider.list_tools()) if tool.name not in ONLINE_SOURCES)
tools = [{"name": name, "tables": sorted(TOOL_TABLES.get(name, ())), "writes": name in WRITES_FILES, "superseded": name in PREVIGENTE}
         for name in names]
tables = {table: dates(table) for table in sorted({table for tool in tools for table in tool["tables"]})}
with open(os.path.join(root, "catalog.json"), "w", encoding="utf-8", newline="\n") as out:
    json.dump({"version": version, "tools": tools, "tables": tables}, out, ensure_ascii=False, indent=1)
print(f"[legal-it] {version}: {len(tools)} local tools, {len(tables)} dated tables")
