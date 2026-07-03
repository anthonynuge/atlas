# Atlas × yazi

Requires the `atlas` binary on PATH (`cargo install --path crates/atlas-cli`
or add `target/release` to PATH).

## Install

Copy `atlas.yazi/` into your yazi plugins directory:

- Linux: `~/.config/yazi/plugins/atlas.yazi`
- Windows: `%APPDATA%\yazi\config\plugins\atlas.yazi`

## Keybindings (`keymap.toml`)

```toml
[[mgr.prepend_keymap]]
on   = ["d", "t"]
run  = "plugin atlas -- trash"
desc = "Atlas: trash selection (undoable)"

[[mgr.prepend_keymap]]
on   = ["d", "u"]
run  = "plugin atlas -- undo"
desc = "Atlas: undo last operation"

[[mgr.prepend_keymap]]
on   = ["d", "r"]
run  = "plugin atlas -- restore"
desc = "Atlas: restore newest trashed item"
```

(On yazi < 25.x use `[[manager.prepend_keymap]]` instead of `[[mgr.prepend_keymap]]`.)
