# poorgit

poorgit is a terminal UI for git, in which you can review and stage changes by what they mean. It began as a poor man's Rust implementation of [lazygit](https://github.com/jesseduffield/lazygit), written to support [semdiff](https://github.com/garthdw/semdiff) and [osc1717e](https://github.com/garthdw/osc1717e).

![poorgit showing the changes to a shopping cart, drawn by semdiff: each changed function has its own heading](docs/media/main.png)

- **Use any diff renderer.** semdiff, [delta](https://github.com/dandavison/delta) and [difftastic](https://github.com/Wilfred/difftastic) draw the diff their own way.
- **Stage from what it draws.** A renderer that uses osc1717e tells poorgit what each row stands for, so you can stage a line, a statement or a whole function with one key.
- **Review where you work.** Read and review GitHub pull requests, or send a comment on a diff to a coding agent running on your machine.
- **Keep your habits.** Most of the panels, keys, menus and settings are lazygit's.

**If you don't need that, use lazygit.** It does more, and many more people use and test it. [Coming from lazygit](docs/coming-from-lazygit.md) lists what poorgit lacks and what it does differently. poorgit isn't affiliated with lazygit, so report its bugs here.

## Status

poorgit is new, and few people have used it. Staging, committing, rebasing, branches, stashes, conflicts and pull requests work. Expect some bugs, and expect details to change before 1.0.

The terminal app is the first UI on a shared core. A native [macOS app](https://github.com/garthdw/poorgit/milestone/2) is in development, and [Windows](https://github.com/garthdw/poorgit/milestone/3) is planned. [Goals](docs/contributing/goals.md) says where poorgit is going.

## Install

On Apple silicon or Linux:

```sh
brew install garthdw/tap/poorgit
```

[Installation](docs/installation.md) covers prebuilt binaries and building from source.

## Use

Run `poorgit` in a git repository. `<space>` stages, `c` commits, `P` pushes, and `?` lists the keys that work where you are.

To stage by function, [set up semdiff](docs/semdiff.md).

## Documentation

Read it at [docs.dewet.dev/poorgit](https://docs.dewet.dev/poorgit/), or here:

- [Getting started](docs/getting-started.md): make a first commit.
- [Using poorgit](docs/using/_index.md): files, commits, branches, conflicts and the rest.
- [Configuration](docs/configuration.md), [keybindings](docs/keybindings.md) and [diff renderers](docs/diff-renderers.md).
- [Architecture](docs/contributing/architecture.md): how it works inside.

## Contributing

See [CONTRIBUTING.md](CONTRIBUTING.md). To report a security problem, see [SECURITY.md](SECURITY.md).

## Licence

[MIT](LICENSE).

poorgit derives from lazygit, which is MIT-licensed, Copyright (c) 2018 Jesse Duffield. Its file icons are lazygit's, and its default colours are from [cyberdream](https://github.com/scottmckendry/cyberdream.nvim). Releases include the licences of the libraries in the binary, in `THIRD-PARTY-LICENSES`.
