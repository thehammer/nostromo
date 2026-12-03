# Keyboard Shortcuts (Help ▸ Keyboard Shortcuts…, ⌘H)

A read-only reference panel listing every shortcut the Mac app has. It lists only: activating a row does nothing.
Esc, ⌘W and ⌘H again close it; the search field has focus on open, ↑/↓ move through rows, and it remembers nothing
between openings.

## How the list is generated

Nothing in the list is hand-maintained per shortcut.

- **Menu shortcuts.** On every opening the panel reads `NSApp.mainMenu`: each visible item with a key equivalent,
  grouped by its top-level menu in menu order. Disabled items are shown dimmed; hidden items are left out. Because
  it reads the live menu, a shortcut added to `MainMenu.swift` appears by itself, and a key the user rebinds in
  Settings ▸ Keyboard shows as bound. Keys are drawn the macOS way (⌃⌥⇧⌘ order; Return, Esc, Tab, Space, arrows).
- **Everything else** (keys a view handles in `keyDown` / `performKeyEquivalent`, the sidebar list, the composer,
  approval cards, the Teri focus, sheets) comes from `ShortcutCatalog.entries`
  (`macOS/Nostromo/UI/Settings/ShortcutCatalog.swift`): one entry per shortcut with its context, keys and a short
  description, and the file(s) that handle it.

Two rows whose keys are the same and that can be active together (same context, or a menu item against any row)
are both marked "also: …". A unit test fails on any such clash that the catalogue does not declare.

## Adding a non-menu shortcut

1. Add a `CatalogShortcut` to `ShortcutCatalog.entries`: the context (reuse an existing name where one fits),
   the keys, a plain description, and the file name(s) that handle the keys.
2. If it deliberately shadows a menu item while its context holds the keyboard (as ⌘F in the Teri focus shadows
   Find…), set `shadows:` to that item's title.
3. If a file handles keys but binds no shortcut of its own (a sheet's Return/Esc default buttons, gesture
   bookkeeping), add it to `ShortcutCatalog.allowlist` with the reason instead.

`ShortcutSourceScanTests` scans the app source for key-handling patterns (`event.keyCode`,
`charactersIgnoringModifiers`, `performKeyEquivalent`, `override func keyDown`, non-empty `keyEquivalent`,
`cancelOperation`, …) and fails, naming the file, when a matching file is in neither the catalogue nor the
allowlist. Menu items need nothing: they are read live.
