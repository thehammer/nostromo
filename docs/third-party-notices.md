# Third-party notices

Nostromo's own code is the repository's. These are the third-party components it is built with, and
the licenses they ask to be shown with copies of them. The Mac app has no About panel of its own (it
uses AppKit's standard one), so this file is where the notices live.

## SwiftTerm 1.18.0

The terminal pane's emulator and view (`macOS/Nostromo/UI/Terminal/NostromoTerminalView.swift`,
`TerminalPaneHostView.swift`). A remote Swift package pinned exactly to 1.18.0, linked into the `Nostromo`
Mac app target only. <https://github.com/migueldeicaza/SwiftTerm>

License: MIT.

```
Copyright (c) 2019-2026 Miguel de Icaza (https://github.com/migueldeicaza)
Copyright (c) 2017-2019, The xterm.js authors (https://github.com/xtermjs/xterm.js)
Copyright (c) 2014-2016, SourceLair Private Company (https://www.sourcelair.com)
Copyright (c) 2012-2013, Christopher Jeffrey (https://github.com/chjj/)

Permission is hereby granted, free of charge, to any person obtaining
a copy of this software and associated documentation files (the
"Software"), to deal in the Software without restriction, including
without limitation the rights to use, copy, modify, merge, publish,
distribute, sublicense, and/or sell copies of the Software, and to
permit persons to whom the Software is furnished to do so, subject to
the following conditions:

The above copyright notice and this permission notice shall be
included in all copies or substantial portions of the Software.

THE SOFTWARE IS PROVIDED "AS IS", WITHOUT WARRANTY OF ANY KIND,
EXPRESS OR IMPLIED, INCLUDING BUT NOT LIMITED TO THE WARRANTIES OF
MERCHANTABILITY, FITNESS FOR A PARTICULAR PURPOSE AND
NONINFRINGEMENT. IN NO EVENT SHALL THE AUTHORS OR COPYRIGHT HOLDERS BE
LIABLE FOR ANY CLAIM, DAMAGES OR OTHER LIABILITY, WHETHER IN AN ACTION
OF CONTRACT, TORT OR OTHERWISE, ARISING FROM, OUT OF OR IN CONNECTION
WITH THE SOFTWARE OR THE USE OR OTHER DEALINGS IN THE SOFTWARE.
```

## A2UI v0.12.0+swift

The described-interface renderer: A2UI's Swift core and SwiftUI renderer, vendored in `Shared/A2UI/a2ui`
(revision `0c08d86cc0437474d860533096a1fe127f133e71`) and linked into both apps through NostromoKit.
<https://github.com/a2ui-project/a2ui>

License: Apache-2.0. The full licence text is `Shared/A2UI/a2ui/LICENSE`; every vendored source file keeps its
Google copyright header. Upstream has no NOTICE file. No modifications: two files are generated from upstream's
JSON by upstream's generator (`Shared/A2UI/README.md`).

```
Copyright 2024 Google LLC
```

## swift-json-schema 0.13.2

`JSONSchema` and `OrderedJSON`, which A2UI builds on, vendored in `Shared/A2UI/swift-json-schema` (revision
`c0a9375ea9cd3fd47d875c98ed7f027ea61c03cb`) and linked into both apps through NostromoKit.
<https://github.com/ajevans99/swift-json-schema>

License: MIT.

```
MIT License

Copyright (c) 2024 Austin Evans

Permission is hereby granted, free of charge, to any person obtaining a copy
of this software and associated documentation files (the "Software"), to deal
in the Software without restriction, including without limitation the rights
to use, copy, modify, merge, publish, distribute, sublicense, and/or sell
copies of the Software, and to permit persons to whom the Software is
furnished to do so, subject to the following conditions:

The above copyright notice and this permission notice shall be included in all
copies or substantial portions of the Software.

THE SOFTWARE IS PROVIDED "AS IS", WITHOUT WARRANTY OF ANY KIND, EXPRESS OR
IMPLIED, INCLUDING BUT NOT LIMITED TO THE WARRANTIES OF MERCHANTABILITY,
FITNESS FOR A PARTICULAR PURPOSE AND NONINFRINGEMENT. IN NO EVENT SHALL THE
AUTHORS OR COPYRIGHT HOLDERS BE LIABLE FOR ANY CLAIM, DAMAGES OR OTHER
LIABILITY, WHETHER IN AN ACTION OF CONTRACT, TORT OR OTHERWISE, ARISING FROM,
OUT OF OR IN CONNECTION WITH THE SOFTWARE OR THE USE OR OTHER DEALINGS IN THE
SOFTWARE.
```

## swift-collections 1.2.1

`OrderedCollections`, used by the two components above. A remote Swift package pinned exactly to 1.2.1
(revision `8c0c0a8b49e080e54e5e328cc552821ff07cd341`) in `Shared/A2UI/Package.swift`, linked into both apps through
NostromoKit. <https://github.com/apple/swift-collections>

License: Apache-2.0 with the Swift Runtime Library Exception. The package's `LICENSE.txt` carries no copyright line
of its own (only the licence text and the exception); its source files read:

```
Copyright (c) 2021 - 2024 Apple Inc. and the Swift project authors
Licensed under Apache License v2.0 with Runtime Library Exception
```

The exception: if you use the Software to compile your source code and portions of it are embedded into the binary
product as a result, you may redistribute that product without providing the attribution that Sections 4(a), 4(b) and
4(d) of the License would otherwise require.

When a pin changes (SwiftTerm, A2UI, swift-json-schema or swift-collections), check its `LICENSE` again and update
this file with it.
