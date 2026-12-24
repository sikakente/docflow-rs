# Interactive guide

A single web page that explains docflow to a beginner: an animated system design diagram, the review rules to play with, a code walkthrough, local setup, deployment diagrams, and the tests and evals.

GitHub shows HTML as source, so open it from a clone:

```sh
open docs/guide/index.html        # macOS; use xdg-open on Linux
```

It needs no server. It works offline too, in a system font.

## Changing it

Edit `template.html`, never `index.html`, then run `make guide` and commit both.

- **Code excerpts** are copied from the repo by [`scripts/build-guide.py`](../../scripts/build-guide.py) with their real line numbers. Run `make guide` after changing code it quotes. If a quoted line has gone, the build stops and names it.
- **Diagrams, test counts, eval scores and the list of gaps** are written by hand in `template.html`. Check them when the architecture, the tests or the eval baseline change.
