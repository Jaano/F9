# Attribution

F9 is licensed under [GPL-3.0-or-later](LICENSE). This file records the origin of its assets and the third-party work that needs a specific credit. [THIRD_PARTY_LICENSES.txt](THIRD_PARTY_LICENSES.txt) lists every bundled library with its license text.

## Assets

| Asset | Author | License |
| --- | --- | --- |
| App icon: `artwork/f9.svg`, `artwork/f9.icns` | @Jaano | GPL-3.0-or-later |

F9 bundles no fonts. It uses fonts installed on the Mac and Apple's SF Symbols through the system API.

## Syntax grammars

Syntax highlighting uses these [tree-sitter](https://github.com/tree-sitter/tree-sitter) grammars, packaged by [Arborium](https://github.com/bearcove/arborium):

| Language | Source | License |
| --- | --- | --- |
| Bash | [tree-sitter/tree-sitter-bash](https://github.com/tree-sitter/tree-sitter-bash) | MIT |
| C | [tree-sitter/tree-sitter-c](https://github.com/tree-sitter/tree-sitter-c) | MIT |
| C++ | [tree-sitter/tree-sitter-cpp](https://github.com/tree-sitter/tree-sitter-cpp) | MIT |
| CSS | [tree-sitter/tree-sitter-css](https://github.com/tree-sitter/tree-sitter-css) | MIT |
| Go | [tree-sitter/tree-sitter-go](https://github.com/tree-sitter/tree-sitter-go) | MIT |
| HTML | [tree-sitter/tree-sitter-html](https://github.com/tree-sitter/tree-sitter-html) | MIT |
| INI | [justinmk/tree-sitter-ini](https://github.com/justinmk/tree-sitter-ini) | Apache-2.0 |
| Java | [tree-sitter/tree-sitter-java](https://github.com/tree-sitter/tree-sitter-java) | MIT |
| JavaScript | [tree-sitter/tree-sitter-javascript](https://github.com/tree-sitter/tree-sitter-javascript) | MIT |
| JSDoc | [tree-sitter/tree-sitter-jsdoc](https://github.com/tree-sitter/tree-sitter-jsdoc) | MIT |
| JSON | [tree-sitter/tree-sitter-json](https://github.com/tree-sitter/tree-sitter-json) | MIT |
| Make | [tree-sitter-grammars/tree-sitter-make](https://github.com/tree-sitter-grammars/tree-sitter-make) | MIT |
| Markdown | [tree-sitter-grammars/tree-sitter-markdown](https://github.com/tree-sitter-grammars/tree-sitter-markdown) | MIT |
| Python | [tree-sitter/tree-sitter-python](https://github.com/tree-sitter/tree-sitter-python) | MIT |
| Rust | [grammar-orchard/tree-sitter-rust-orchard](https://codeberg.org/grammar-orchard/tree-sitter-rust-orchard) | MIT |
| SQL | [DerekStride/tree-sitter-sql](https://github.com/DerekStride/tree-sitter-sql) | MIT |
| Swift | [alex-pinkus/tree-sitter-swift](https://github.com/alex-pinkus/tree-sitter-swift) | MIT |
| TOML | [tree-sitter-grammars/tree-sitter-toml](https://github.com/tree-sitter-grammars/tree-sitter-toml) | MIT |
| TypeScript | [tree-sitter/tree-sitter-typescript](https://github.com/tree-sitter/tree-sitter-typescript) | MIT |
| XML | [tree-sitter-grammars/tree-sitter-xml](https://github.com/tree-sitter-grammars/tree-sitter-xml) | MIT |
| YAML | [tree-sitter-grammars/tree-sitter-yaml](https://github.com/tree-sitter-grammars/tree-sitter-yaml) | MIT |

## License choices

Some libraries offer a choice of licenses. Where one of the options is GPL-2.0, F9 uses the other:

| Library | Offered | Used by F9 |
| --- | --- | --- |
| `self_cell` | Apache-2.0 or GPL-2.0 | Apache-2.0 |
| `zstd`, bundled in `zstd-sys` | BSD-3-Clause or GPL-2.0 | BSD-3-Clause |
| Jitter Entropy, bundled in `aws-lc-sys` | BSD-3-Clause or GPL-2.0 | BSD-3-Clause |
