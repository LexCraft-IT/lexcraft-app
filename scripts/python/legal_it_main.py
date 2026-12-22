"""Starts mcp-legal-it over stdio from the folder the app ships (lexcraft-core's spec 2026-12-21-app-calculators-design).

Run as `python -I -B <resources>/legal-it/main.py`. The packages are registered as a site folder, not only put on the
path: on Windows pywin32 (which `mcp` imports) is found only through its `.pth` file. They come before the scrapers'
own packages, which stay behind for the ones both use at the same version (scripts/fetch-python.mjs).
"""
import os
import site
import sys

here = os.path.dirname(os.path.abspath(__file__))
before = list(sys.path)
site.addsitedir(os.path.join(here, "site-packages"))
added = [entry for entry in sys.path if entry not in before]
sys.path[:] = [here, *added, *before]

if __name__ == "__main__":
    os.umask(0o077)  # a procura carries the client's name: every file it writes is the user's alone
    from mcp_legal_it.cli import main

    main([])
