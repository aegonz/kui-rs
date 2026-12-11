# Contributing to KUI

KUI is a native GPU UI framework for Rust.

## How this repository works

This repository is a one-way export of a private working repository. Code
arrives here only through that export, so nothing is merged here directly.

- **Issues are welcome:** bug reports, questions and ideas.
- **Pull requests are read.** When one is accepted, its change is ported by
  hand into the working repository and arrives here with the next export.
  The pull request is then closed with a note saying so.
- **Security problems** go through [SECURITY.md](SECURITY.md), never a
  public issue.

## Commit messages

Commits follow [Conventional Commits](https://www.conventionalcommits.org/en/v1.0.0/),
for example `feat(widgets): ...`, `fix(text): ...` or `perf(core): ...`. The
changelog is built from them, so a pull request titled the same way is the
easiest to port.

## License

Unless you say otherwise, a contribution you submit is dual licensed under
the MIT and Apache-2.0 licenses, as the README describes.
