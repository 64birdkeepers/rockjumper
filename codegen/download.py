"""Downloads for the generators, asked for again when a connection fails.

A run fetches thousands of files, many in parallel, and one failed lookup or cut-off answer should
not stop it. A missing file is an `HTTPError` and raised at once, as some generators skip what a
release does not have.
"""

import http.client
import os
import sys
import time
import urllib.error
import urllib.request

TRIES = 5


def fetched(url):
    """The bytes at `url`, after up to `TRIES` attempts one, two, four and eight seconds apart."""
    for attempt in range(TRIES):
        try:
            with urllib.request.urlopen(url) as handle:
                return handle.read()
        except urllib.error.HTTPError:
            raise
        except (OSError, http.client.HTTPException) as error:
            if attempt == TRIES - 1:
                raise
            print(f"  {url}: {error}, again in {2**attempt} s", file=sys.stderr)
            time.sleep(2**attempt)


def download(url, path):
    """`url` saved at `path`, written beside it first, so no half file looks cached."""
    data = fetched(url)
    partial = f"{path}.part"
    with open(partial, "wb") as handle:
        handle.write(data)
    os.replace(partial, path)
