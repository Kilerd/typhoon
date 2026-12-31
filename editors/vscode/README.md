# Typhoon for Visual Studio Code

Support for the [Typhoon](https://github.com/Kilerd/typhoon) programming language, files that end with `.ty`:
highlighting, and everything that the language server in the compiler has to offer.

- Diagnostics while you type, the same as those of `typhoon check`
- Completion of members, names in scope and imports
- Hover, go to definition, find all references, rename
- The outline of a file, and formatting like `typhoon fmt`
- The sources of the standard library, to read: go to the definition of a name that comes from there

## What it needs

- VS Code 1.91 or later, on Linux or macOS.
- The `typhoon` compiler, which the extension does not bring along. Get one from the
  [releases](https://github.com/Kilerd/typhoon/releases) or
  [build it](https://github.com/Kilerd/typhoon#building), and put it in `PATH` or set `typhoon.server.path`. Outline,
  references, rename and completion need a compiler that is newer than `v0.2.2`.
- A trusted workspace. The extension runs the program that `typhoon.server.path` names, so it stays off, highlighting
  included, until you trust the workspace.

## Settings

| Setting | Default | |
|---|---|---|
| `typhoon.server.path` | `typhoon` | The compiler: a name to look for in `PATH`, or a path, which is relative to the first folder of the workspace. It has to be `typhoon` itself or a script that ends with `exec typhoon "$@"`, as the extension stops the process that it started and no child of it. |
| `typhoon.entries` | `[]` | The entry files of your programs, such as `["main.ty"]`, relative to a folder of the workspace. |
| `typhoon.trace.server` | `off` | What is logged of the messages between VS Code and the server, in the output channel "Typhoon" once its log level is "Trace": nothing, their names and why a request failed (`messages`), or all of them (`verbose`). |

List every program of the window in `typhoon.entries`. A file that no entry loads is checked on its own, without the
methods that other modules give to a type; and references and renames only look at the programs in the list and at the
files that are open. There is one server, and one list, for the whole window. An entry stands for the first folder that
has the file, so open two folders that both have a `main.ty` in two windows.

A change of the first two settings, or of the folders in the window, starts the server again. The command **Typhoon:
Restart Language Server** does so at any time, and is the way to go on after the server has stopped by itself.

The log of the server is in the output channel "Typhoon" and never has the text of your files in it. The messages have,
so look through a log with `verbose` before you pass it on.

## Building it

The extension is not in the Marketplace. With Node 22 or later, in `editors/vscode` of the repository:

```sh
npm ci --ignore-scripts
npm run compile
npx vsce package
code --install-extension typhoon-0.1.0.vsix
```

`npm ci` installs what `package-lock.json` pins, and no package runs a script of its own.
