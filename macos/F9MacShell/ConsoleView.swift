import Cocoa
import CoreGraphics
import CoreText
import ImageIO

// MARK: - Standalone Option-Tap State Machine

/// Tracks macOS `flagsChanged` / key / mouse transitions so a standalone Option press+release
/// (with no intervening key, mouse click, or other modifier) dispatches `F9_KEY_STANDALONE_OPTION_TAP` (`F9`).
public struct OptionTapTracker {
    private var optionPending = false

    public init() {}

    /// Call on `flagsChanged(with:)`. Returns `true` when a standalone Option tap just completed.
    public mutating func handleFlagsChanged(_ flags: NSEvent.ModifierFlags) -> Bool {
        let relevant = flags.intersection([.option, .command, .control, .shift])
        if relevant == [.option] {
            optionPending = true
            return false
        }
        if relevant.isEmpty && optionPending {
            optionPending = false
            return true
        }
        // Any other modifier pressed alongside Option cancels standalone tap.
        optionPending = false
        return false
    }

    /// Cancels a pending Option tap when any key or mouse button is pressed while Option is down.
    public mutating func cancelPending() {
        optionPending = false
    }
}

// MARK: - QuickEdit Selection State

/// Mouse screen selection in character-cell space, anchored where the drag started.
/// Reading-order selections span whole rows between the endpoints; block selections cover the
/// rectangle between them.
public struct QuickEditSelection: Equatable {
    public var anchorCol: Int
    public var anchorRow: Int
    public var currentCol: Int
    public var currentRow: Int
    public var blockMode: Bool

    public var minRow: Int { min(anchorRow, currentRow) }
    public var maxRow: Int { max(anchorRow, currentRow) }

    /// Inclusive column span selected in `row` of a grid `columnCount` wide.
    public func columns(inRow row: Int, columnCount: Int) -> ClosedRange<Int>? {
        guard columnCount > 0, row >= minRow, row <= maxRow else { return nil }
        let first: Int
        let last: Int
        if blockMode {
            first = min(anchorCol, currentCol)
            last = max(anchorCol, currentCol)
        } else {
            let anchorFirst = (anchorRow, anchorCol) <= (currentRow, currentCol)
            let start = anchorFirst ? (anchorRow, anchorCol) : (currentRow, currentCol)
            let end = anchorFirst ? (currentRow, currentCol) : (anchorRow, anchorCol)
            first = row == start.0 ? start.1 : 0
            last = row == end.0 ? end.1 : columnCount - 1
        }
        let clampedLast = min(last, columnCount - 1)
        return first <= clampedLast ? max(0, first)...clampedLast : nil
    }
}

// MARK: - Production CoreText + PUA Atlas Renderer

/// Statically linked CoreText + CoreGraphics renderer consuming Rust's zero-copy `F9GridView`.
/// Supports batched `CTFontDrawGlyphs`, extended Unicode fallback fonts, complete 1-cell
/// PUA `U+E000..=U+E0FF` vector + mask/RGBA glyphs (including `F9 Classic` thin top borders),
/// style flags (`BOLD`/`UNDERLINE`/`STRIKETHROUGH`), `WIDE_CONTINUATION`, and live font reload.
public final class F9ConsoleRenderer {
    public private(set) var fontName: String
    public private(set) var fontSize: CGFloat
    public private(set) var font: CTFont
    public private(set) var boldFont: CTFont
    public private(set) var cellWidth: CGFloat = 9
    public private(set) var cellHeight: CGFloat = 18
    public private(set) var ascent: CGFloat = 14
    private var asciiGlyphs: [CGGlyph] = []
    private var asciiBoldGlyphs: [CGGlyph] = []
    private var fallbackGlyphCache: [UInt32: (CTFont, CGGlyph)] = [:]
    private var customGlyphImages: [UInt32: (image: CGImage, isMask: Bool)] = [:]
    public private(set) var pixelArtScaling: Bool = false
    private var assetFont: (name: String, size: CGFloat)?

    private struct ThemeGlyphAssetPayload: Decodable {
        let codepoint: UInt32
        let file: String
        let is_mask: Bool
    }

    private struct ThemeAssetsPayload: Decodable {
        let theme_name: String
        let theme_dir: String?
        let font_family: String?
        let font_bundled: String?
        let font_size: UInt16?
        let pixel_art_scaling: Bool
        let glyphs: [ThemeGlyphAssetPayload]
    }

    /// Applies bundled theme fonts (`font.bundled`), `pixel_art_scaling`, and Mask/RGBA PNG/SVG
    /// custom glyph assets loaded from `f9_runtime_active_theme_assets_json`. With `keepingZoom`,
    /// a theme that asks for the same font as the last one keeps the size set with `Cmd++`.
    public func applyThemeAssets(jsonData: Data, keepingZoom: Bool = false) {
        guard let payload = try? JSONDecoder().decode(ThemeAssetsPayload.self, from: jsonData) else {
            return
        }
        self.pixelArtScaling = payload.pixel_art_scaling
        self.customGlyphImages.removeAll(keepingCapacity: true)

        if let dir = payload.theme_dir {
            if let bundled = payload.font_bundled, !bundled.isEmpty {
                let fontURL = URL(fileURLWithPath: dir).appendingPathComponent(bundled)
                if FileManager.default.fileExists(atPath: fontURL.path) {
                    CTFontManagerRegisterFontsForURL(fontURL as CFURL, .process, nil)
                }
            }
            for item in payload.glyphs {
                let glyphURL = URL(fileURLWithPath: dir).appendingPathComponent(item.file)
                if let img = loadGlyphCGImage(from: glyphURL) {
                    self.customGlyphImages[item.codepoint] = (img, item.is_mask)
                }
            }
        }
        if let fam = payload.font_family, !fam.isEmpty {
            let sz = payload.font_size.map { CGFloat($0) } ?? self.fontSize
            let unchanged = assetFont.map { $0.name == fam && $0.size == sz } ?? false
            assetFont = (fam, sz)
            if !(keepingZoom && unchanged) {
                reloadFont(name: fam, size: sz)
            }
        }
    }

    private func loadGlyphCGImage(from url: URL) -> CGImage? {
        if let src = CGImageSourceCreateWithURL(url as CFURL, nil),
           let cg = CGImageSourceCreateImageAtIndex(src, 0, nil) {
            return cg
        }
        if let nsImage = NSImage(contentsOf: url) {
            var rect = NSRect(origin: .zero, size: nsImage.size)
            return nsImage.cgImage(forProposedRect: &rect, context: nil, hints: nil)
        }
        return nil
    }

    public init(fontName: String = "Menlo", fontSize: CGFloat = 15.0) {
        self.fontName = fontName
        self.fontSize = fontSize
        let base = CTFontCreateWithName(fontName as CFString, fontSize, nil)
        self.font = base
        self.boldFont = CTFontCreateCopyWithSymbolicTraits(base, fontSize, nil, .boldTrait, .boldTrait) ?? base
        rebuildFontMetrics(name: fontName, size: fontSize)
    }

    /// Reloads the console font live, recalculating cell geometry and clearing glyph caches.
    public func reloadFont(name: String, size: CGFloat) {
        let clampedSize = max(8.0, min(size, 48.0))
        rebuildFontMetrics(name: name, size: clampedSize)
    }

    private func rebuildFontMetrics(name: String, size: CGFloat) {
        let ctFont = CTFontCreateWithName(name as CFString, size, nil)
        let ctBold = CTFontCreateCopyWithSymbolicTraits(ctFont, size, nil, .boldTrait, .boldTrait) ?? ctFont
        self.fontName = name
        self.fontSize = size
        self.font = ctFont
        self.boldFont = ctBold

        let asc = CTFontGetAscent(ctFont)
        let desc = CTFontGetDescent(ctFont)
        let lead = CTFontGetLeading(ctFont)
        self.ascent = ceil(asc)
        self.cellHeight = ceil(asc + desc + lead)

        var chars: [UniChar] = (0..<128).map { UniChar($0) }
        var glyphs = [CGGlyph](repeating: 0, count: 128)
        CTFontGetGlyphsForCharacters(ctFont, &chars, &glyphs, 128)
        var boldGlyphs = [CGGlyph](repeating: 0, count: 128)
        CTFontGetGlyphsForCharacters(ctBold, &chars, &boldGlyphs, 128)
        var advances = [CGSize](repeating: .zero, count: 128)
        CTFontGetAdvancesForGlyphs(ctFont, .horizontal, &glyphs, &advances, 128)

        self.asciiGlyphs = glyphs
        self.asciiBoldGlyphs = boldGlyphs
        self.fallbackGlyphCache.removeAll(keepingCapacity: true)
        let mWidth = advances[Int(Character("M").asciiValue ?? 77)].width
        self.cellWidth = ceil(max(mWidth, size * 0.6))
    }

    public func pixelSize(cols: Int, rows: Int) -> CGSize {
        CGSize(width: CGFloat(cols) * cellWidth, height: CGFloat(rows) * cellHeight)
    }

    public func gridDimensions(for viewSize: CGSize) -> (cols: UInt16, rows: UInt16) {
        let cols = max(40, Int(floor(viewSize.width / cellWidth)))
        let rows = max(12, Int(floor(viewSize.height / cellHeight)))
        return (UInt16(min(cols, 512)), UInt16(min(rows, 256)))
    }

    /// Renders `F9GridView` into `ctx` (flipped top-left coordinates), optionally highlighting `quickEdit`
    /// and the frame button under `pointer`.
    public func render(
        grid: F9GridView,
        into ctx: CGContext,
        quickEdit: QuickEditSelection? = nil,
        pointer: (col: Int, row: Int)? = nil
    ) {
        guard let cellsPtr = grid.cells, grid.cols > 0, grid.rows > 0 else { return }
        let cols = Int(grid.cols)
        let rows = Int(grid.rows)
        let buffer = UnsafeBufferPointer(start: cellsPtr, count: grid.len)

        ctx.saveGState()
        ctx.setShouldAntialias(true)
        ctx.setAllowsFontSmoothing(true)

        // Pass 1: Coalesced horizontal background runs + F9 rounded surfaces
        let f9SurfaceMask = UInt16(F9_CELL_FLAG_F9_BUTTON | F9_CELL_FLAG_F9_CAPTION | F9_CELL_FLAG_F9_BEAD)
        let keycapFlag = UInt16(F9_CELL_FLAG_KEYCAP)
        for r in 0..<rows {
            let y = CGFloat(r) * cellHeight
            let rowStart = r * cols
            var c = 0
            while c < cols {
                let cell = buffer[rowStart + c]
                if (cell.flags & UInt16(F9_CELL_FLAG_F9_SURFACE_START)) != 0,
                   (cell.flags & f9SurfaceMask) != 0 {
                    let surfaceKind = cell.flags & f9SurfaceMask
                    let isButton = (surfaceKind & UInt16(F9_CELL_FLAG_F9_BUTTON)) != 0
                    let isFocused = (cell.flags & UInt16(F9_CELL_FLAG_F9_FOCUSED)) != 0
                    var end = c + 1
                    while end < cols,
                          (buffer[rowStart + end].flags & surfaceKind) != 0,
                          (buffer[rowStart + end].flags & UInt16(F9_CELL_FLAG_F9_SURFACE_START)) == 0 {
                        end += 1
                    }
                    let backdrop = cell.bg
                    let surfaceBg = (end > c + 1) ? buffer[rowStart + c + 1].bg : cell.bg
                    let surfaceFg = (end > c + 1) ? buffer[rowStart + c + 1].fg : cell.fg
                    let spanRect = CGRect(
                        x: CGFloat(c) * cellWidth,
                        y: y,
                        width: CGFloat(end - c) * cellWidth,
                        height: cellHeight
                    )
                    if (surfaceKind & UInt16(F9_CELL_FLAG_F9_BEAD)) != 0 {
                        let pointed = pointer.map { $0.row == r && (c..<end).contains($0.col) } ?? false
                        drawF9Bead(in: spanRect, fill: backdrop, outline: pointed ? surfaceFg : cell.fg, ctx: ctx)
                        c = end
                        continue
                    }
                    drawF9Surface(
                        in: spanRect,
                        backdrop: backdrop,
                        surfaceBg: surfaceBg,
                        surfaceFg: surfaceFg,
                        isButton: isButton,
                        isFocused: isFocused,
                        ctx: ctx
                    )
                    if isButton {
                        var at = c + 1
                        while at < end {
                            at = (buffer[rowStart + at].flags & keycapFlag) != 0
                                ? drawKeycap(buffer, rowStart: rowStart, from: at, cols: end, y: y, rounded: true, ctx: ctx)
                                : at + 1
                        }
                    }
                    c = end
                    continue
                }
                if c > 0, (cell.flags & keycapFlag) != 0 {
                    c = drawKeycap(buffer, rowStart: rowStart, from: c, cols: cols, y: y, rounded: false, ctx: ctx)
                    continue
                }
                let bg = cell.bg
                var end = c + 1
                while end < cols,
                      sameColor(buffer[rowStart + end].bg, bg),
                      (buffer[rowStart + end].flags & (UInt16(F9_CELL_FLAG_F9_SURFACE_START) | keycapFlag)) == 0 {
                    end += 1
                }
                setFill(ctx, bg)
                ctx.fill(CGRect(
                    x: CGFloat(c) * cellWidth,
                    y: y,
                    width: CGFloat(end - c) * cellWidth,
                    height: cellHeight
                ))
                c = end
            }
        }

        // Pass 2: Batched CoreText glyphs + 1-cell PUA custom glyphs (U+E000..=U+E0FF)
        var batchGlyphs: [CGGlyph] = []
        var batchPositions: [CGPoint] = []
        batchGlyphs.reserveCapacity(cols)
        batchPositions.reserveCapacity(cols)
        var inputCursor: (rect: CGRect, color: F9RgbColor)?

        ctx.textMatrix = CGAffineTransform(scaleX: 1.0, y: -1.0)

        for r in 0..<rows {
            let rowY = CGFloat(r) * cellHeight
            let baselineY = rowY + ascent
            let rowStart = r * cols
            var currentFg = F9RgbColor(r: 0, g: 0, b: 0, a: 0)
            var currentBold = false

            func flushBatch() {
                guard !batchGlyphs.isEmpty else { return }
                setFill(ctx, currentFg)
                let activeFont = currentBold ? boldFont : font
                CTFontDrawGlyphs(activeFont, batchGlyphs, batchPositions, batchGlyphs.count, ctx)
                batchGlyphs.removeAll(keepingCapacity: true)
                batchPositions.removeAll(keepingCapacity: true)
            }

            for c in 0..<cols {
                let cell = buffer[rowStart + c]
                if (cell.flags & UInt16(F9_CELL_FLAG_WIDE_CONTINUATION)) != 0 {
                    continue
                }
                let cp = cell.codepoint
                let rect = CGRect(
                    x: CGFloat(c) * cellWidth,
                    y: rowY,
                    width: cellWidth,
                    height: cellHeight
                )
                if (cell.flags & UInt16(F9_CELL_FLAG_INPUT_CURSOR)) != 0,
                   (cell.flags & UInt16(F9_CELL_FLAG_INPUT_CURSOR_BLOCK)) == 0 {
                    inputCursor = (CGRect(x: rect.minX, y: rect.maxY - 3, width: cellWidth, height: 2), cell.fg)
                }

                // Underline / strikethrough decorations
                if (cell.flags & UInt16(F9_CELL_FLAG_UNDERLINE)) != 0 {
                    flushBatch()
                    setFill(ctx, cell.fg)
                    ctx.fill(CGRect(x: rect.minX, y: baselineY + 1.5, width: cellWidth, height: 1.0))
                }
                if (cell.flags & UInt16(F9_CELL_FLAG_STRIKETHROUGH)) != 0 {
                    flushBatch()
                    setFill(ctx, cell.fg)
                    ctx.fill(CGRect(x: rect.minX, y: rect.midY, width: cellWidth, height: 1.0))
                }

                if cp == 0x20 {
                    continue
                }

                if (cp & ~0xFF) == 0xE000 {
                    flushBatch()
                    let thinTop = (cell.flags & UInt16(F9_CELL_FLAG_THIN_TOP_BORDER)) != 0
                    let f9Chrome = (cell.flags & UInt16(F9_CELL_FLAG_F9_CHROME)) != 0
                    drawCustomGlyph(
                        cp,
                        in: rect,
                        fg: cell.fg,
                        bg: cell.bg,
                        thinTop: thinTop,
                        f9Chrome: f9Chrome,
                        ctx: ctx
                    )
                    continue
                }

                let isBold = (cell.flags & UInt16(F9_CELL_FLAG_BOLD)) != 0
                if !batchGlyphs.isEmpty && (!sameColor(currentFg, cell.fg) || currentBold != isBold) {
                    flushBatch()
                }
                currentFg = cell.fg
                currentBold = isBold

                if cp < 128 {
                    let glyph = isBold ? asciiBoldGlyphs[Int(cp)] : asciiGlyphs[Int(cp)]
                    if glyph != 0 {
                        batchGlyphs.append(glyph)
                        batchPositions.append(CGPoint(x: rect.minX, y: -baselineY))
                    }
                    continue
                }

                // Non-ASCII BMP or supplementary scalar (with CoreText fallback font lookup)
                let (resolvedFont, glyph) = resolveUnicodeGlyph(cp, bold: isBold)
                if glyph != 0 {
                    if resolvedFont === (isBold ? boldFont : font) {
                        batchGlyphs.append(glyph)
                        batchPositions.append(CGPoint(x: rect.minX, y: -baselineY))
                    } else {
                        flushBatch()
                        setFill(ctx, cell.fg)
                        var g = glyph
                        var pos = CGPoint(x: rect.minX, y: -baselineY)
                        CTFontDrawGlyphs(resolvedFont, &g, &pos, 1, ctx)
                    }
                }
            }
            flushBatch()
        }

        if let inputCursor {
            setFill(ctx, inputCursor.color)
            ctx.fill(inputCursor.rect)
        }

        // Pass 3: translucent selection overlay in the system text-selection color.
        if let sel = quickEdit, grid.rows > 0 {
            let columnCount = Int(grid.cols)
            let color = NSColor.selectedTextBackgroundColor.withAlphaComponent(0.45)
            ctx.setFillColor((color.usingColorSpace(.deviceRGB) ?? color).cgColor)
            let firstRow = max(0, sel.minRow)
            let lastRow = min(Int(grid.rows) - 1, sel.maxRow)
            if firstRow <= lastRow {
                for row in firstRow...lastRow {
                    guard let span = sel.columns(inRow: row, columnCount: columnCount) else { continue }
                    ctx.fill(CGRect(
                        x: CGFloat(span.lowerBound) * cellWidth,
                        y: CGFloat(row) * cellHeight,
                        width: CGFloat(span.count) * cellWidth,
                        height: cellHeight
                    ))
                }
            }
        }

        ctx.restoreGState()
    }

    private func resolveUnicodeGlyph(_ cp: UInt32, bold: Bool) -> (CTFont, CGGlyph) {
        let baseFont = bold ? boldFont : font
        if cp <= 0xFFFF {
            var u = UniChar(cp)
            var g: CGGlyph = 0
            if CTFontGetGlyphsForCharacters(baseFont, &u, &g, 1), g != 0 {
                return (baseFont, g)
            }
        }
        if let cached = fallbackGlyphCache[cp] {
            return cached
        }
        guard let scalar = UnicodeScalar(cp) else { return (baseFont, 0) }
        let str = String(scalar) as CFString
        let fallback = CTFontCreateForString(baseFont, str, CFRange(location: 0, length: CFStringGetLength(str)))
        var utf16 = Array(String(scalar).utf16)
        var glyphs = [CGGlyph](repeating: 0, count: utf16.count)
        let ok = CTFontGetGlyphsForCharacters(fallback, &utf16, &glyphs, utf16.count)
        let glyph = ok ? glyphs[0] : 0
        let entry = (fallback, glyph)
        if fallbackGlyphCache.count < 2048 {
            fallbackGlyphCache[cp] = entry
        }
        return entry
    }

    /// Complete 1-cell PUA `U+E000..=U+E0FF` vector + mask/RGBA chrome atlas.
    private func drawCustomGlyph(
        _ cp: UInt32,
        in rect: CGRect,
        fg: F9RgbColor,
        bg: F9RgbColor,
        thinTop: Bool,
        f9Chrome: Bool,
        ctx: CGContext
    ) {
        if let custom = customGlyphImages[cp] {
            ctx.saveGState()
            ctx.interpolationQuality = pixelArtScaling ? .none : .high
            // Flip rect vertically inside flipped NSView context so CGImage draws right-side up.
            ctx.translateBy(x: rect.minX, y: rect.maxY)
            ctx.scaleBy(x: 1.0, y: -1.0)
            let localRect = CGRect(origin: .zero, size: rect.size)
            if custom.isMask {
                ctx.clip(to: localRect, mask: custom.image)
                setFill(ctx, fg)
                ctx.fill(localRect)
            } else {
                ctx.draw(custom.image, in: localRect)
            }
            ctx.restoreGState()
            return
        }
        if f9Chrome {
            drawF9ChromeGlyph(cp, in: rect, fg: fg, bg: bg, ctx: ctx)
            return
        }
        let outerStroke: CGFloat = max(1.0, round(cellWidth * 0.16))
        let topStroke: CGFloat = thinTop ? max(1.0, round(outerStroke * 0.6)) : outerStroke
        let innerStroke: CGFloat = max(1.0, round(cellWidth * 0.12))
        let midX = floor(rect.midX)
        let midY = floor(rect.midY)
        setFill(ctx, fg)

        switch cp {
        // Outer box (edge-aligned rules)
        case 0xE000: // OuterTopLeft
            ctx.fill(CGRect(x: rect.minX, y: rect.minY, width: rect.width, height: topStroke))
            ctx.fill(CGRect(x: rect.minX, y: rect.minY, width: outerStroke, height: rect.height))
        case 0xE001: // OuterTopRight
            ctx.fill(CGRect(x: rect.minX, y: rect.minY, width: rect.width, height: topStroke))
            ctx.fill(CGRect(x: rect.maxX - outerStroke, y: rect.minY, width: outerStroke, height: rect.height))
        case 0xE002: // OuterBottomLeft
            ctx.fill(CGRect(x: rect.minX, y: rect.maxY - outerStroke, width: rect.width, height: outerStroke))
            ctx.fill(CGRect(x: rect.minX, y: rect.minY, width: outerStroke, height: rect.height))
        case 0xE003: // OuterBottomRight
            ctx.fill(CGRect(x: rect.minX, y: rect.maxY - outerStroke, width: rect.width, height: outerStroke))
            ctx.fill(CGRect(x: rect.maxX - outerStroke, y: rect.minY, width: outerStroke, height: rect.height))
        case 0xE004: // OuterTop
            ctx.fill(CGRect(x: rect.minX, y: rect.minY, width: rect.width, height: topStroke))
        case 0xE005: // OuterBottom
            ctx.fill(CGRect(x: rect.minX, y: rect.maxY - outerStroke, width: rect.width, height: outerStroke))
        case 0xE006: // OuterLeft
            ctx.fill(CGRect(x: rect.minX, y: rect.minY, width: outerStroke, height: rect.height))
        case 0xE007: // OuterRight
            ctx.fill(CGRect(x: rect.maxX - outerStroke, y: rect.minY, width: outerStroke, height: rect.height))
        case 0xE009: // OuterTeeLeft
            ctx.fill(CGRect(x: rect.minX, y: rect.minY, width: outerStroke, height: rect.height))
            ctx.fill(CGRect(x: rect.minX, y: midY, width: rect.width, height: innerStroke))
        case 0xE00A: // OuterTeeRight
            ctx.fill(CGRect(x: rect.maxX - outerStroke, y: rect.minY, width: outerStroke, height: rect.height))
            ctx.fill(CGRect(x: rect.minX, y: midY, width: rect.width, height: innerStroke))
        case 0xE00B: // OuterTeeTop
            ctx.fill(CGRect(x: rect.minX, y: rect.minY, width: rect.width, height: topStroke))
            ctx.fill(CGRect(x: midX, y: rect.minY, width: innerStroke, height: rect.height))
        case 0xE00C: // OuterTeeBottom
            ctx.fill(CGRect(x: rect.minX, y: rect.maxY - outerStroke, width: rect.width, height: outerStroke))
            ctx.fill(CGRect(x: midX, y: rect.minY, width: innerStroke, height: rect.height))

        // Inner box & junctions (center-aligned rules)
        case 0xE020: // InnerTopLeft
            ctx.fill(CGRect(x: midX, y: midY, width: rect.maxX - midX, height: innerStroke))
            ctx.fill(CGRect(x: midX, y: midY, width: innerStroke, height: rect.maxY - midY))
        case 0xE021: // InnerTopRight
            ctx.fill(CGRect(x: rect.minX, y: midY, width: midX - rect.minX + innerStroke, height: innerStroke))
            ctx.fill(CGRect(x: midX, y: midY, width: innerStroke, height: rect.maxY - midY))
        case 0xE022: // InnerBottomLeft
            ctx.fill(CGRect(x: midX, y: midY, width: rect.maxX - midX, height: innerStroke))
            ctx.fill(CGRect(x: midX, y: rect.minY, width: innerStroke, height: midY - rect.minY + innerStroke))
        case 0xE023: // InnerBottomRight
            ctx.fill(CGRect(x: rect.minX, y: midY, width: midX - rect.minX + innerStroke, height: innerStroke))
            ctx.fill(CGRect(x: midX, y: rect.minY, width: innerStroke, height: midY - rect.minY + innerStroke))
        case 0xE024: // InnerHoriz
            ctx.fill(CGRect(x: rect.minX, y: midY, width: rect.width, height: innerStroke))
        case 0xE025: // InnerVert
            ctx.fill(CGRect(x: midX, y: rect.minY, width: innerStroke, height: rect.height))
        case 0xE026: // InnerTeeLeft
            ctx.fill(CGRect(x: midX, y: rect.minY, width: innerStroke, height: rect.height))
            ctx.fill(CGRect(x: midX, y: midY, width: rect.maxX - midX, height: innerStroke))
        case 0xE027: // InnerTeeRight
            ctx.fill(CGRect(x: midX, y: rect.minY, width: innerStroke, height: rect.height))
            ctx.fill(CGRect(x: rect.minX, y: midY, width: midX - rect.minX + innerStroke, height: innerStroke))
        case 0xE028: // InnerTeeTop
            ctx.fill(CGRect(x: rect.minX, y: midY, width: rect.width, height: innerStroke))
            ctx.fill(CGRect(x: midX, y: midY, width: innerStroke, height: rect.maxY - midY))
        case 0xE029: // InnerTeeBottom
            ctx.fill(CGRect(x: rect.minX, y: midY, width: rect.width, height: innerStroke))
            ctx.fill(CGRect(x: midX, y: rect.minY, width: innerStroke, height: midY - rect.minY + innerStroke))
        case 0xE02A: // InnerCross
            ctx.fill(CGRect(x: rect.minX, y: midY, width: rect.width, height: innerStroke))
            ctx.fill(CGRect(x: midX, y: rect.minY, width: innerStroke, height: rect.height))

        // Scrollbars (vertical & horizontal)
        case 0xE030: // ScrollTrackVert
            ctx.setFillColor(red: CGFloat(fg.r) / 255.0, green: CGFloat(fg.g) / 255.0, blue: CGFloat(fg.b) / 255.0, alpha: 0.30)
            ctx.fill(rect.insetBy(dx: 1, dy: 0))
        case 0xE031: // ScrollThumbVert
            ctx.fill(rect.insetBy(dx: 1, dy: 1))
        case 0xE032: // ScrollArrowUp
            ctx.beginPath()
            ctx.move(to: CGPoint(x: rect.midX, y: rect.minY + 3))
            ctx.addLine(to: CGPoint(x: rect.maxX - 2, y: rect.maxY - 3))
            ctx.addLine(to: CGPoint(x: rect.minX + 2, y: rect.maxY - 3))
            ctx.closePath()
            ctx.fillPath()
        case 0xE033: // ScrollArrowDown
            ctx.beginPath()
            ctx.move(to: CGPoint(x: rect.minX + 2, y: rect.minY + 3))
            ctx.addLine(to: CGPoint(x: rect.maxX - 2, y: rect.minY + 3))
            ctx.addLine(to: CGPoint(x: rect.midX, y: rect.maxY - 3))
            ctx.closePath()
            ctx.fillPath()
        case 0xE034: // ScrollTrackHoriz
            ctx.setFillColor(red: CGFloat(fg.r) / 255.0, green: CGFloat(fg.g) / 255.0, blue: CGFloat(fg.b) / 255.0, alpha: 0.30)
            ctx.fill(rect.insetBy(dx: 0, dy: 2))
        case 0xE035: // ScrollThumbHoriz
            ctx.fill(rect.insetBy(dx: 1, dy: 2))
        case 0xE036: // ScrollArrowLeft
            ctx.beginPath()
            ctx.move(to: CGPoint(x: rect.minX + 2, y: rect.midY))
            ctx.addLine(to: CGPoint(x: rect.maxX - 2, y: rect.minY + 3))
            ctx.addLine(to: CGPoint(x: rect.maxX - 2, y: rect.maxY - 3))
            ctx.closePath()
            ctx.fillPath()
        case 0xE037: // ScrollArrowRight
            ctx.beginPath()
            ctx.move(to: CGPoint(x: rect.maxX - 2, y: rect.midY))
            ctx.addLine(to: CGPoint(x: rect.minX + 2, y: rect.minY + 3))
            ctx.addLine(to: CGPoint(x: rect.minX + 2, y: rect.maxY - 3))
            ctx.closePath()
            ctx.fillPath()

        // Graphical dialog controls
        case 0xE040: // CheckboxUnchecked
            let box = rect.insetBy(dx: 1, dy: max(2, (rect.height - rect.width) * 0.5))
            ctx.setStrokeColor(red: CGFloat(fg.r) / 255.0, green: CGFloat(fg.g) / 255.0, blue: CGFloat(fg.b) / 255.0, alpha: 1.0)
            ctx.setLineWidth(1.3)
            ctx.stroke(box)
        case 0xE041: // CheckboxChecked
            let box = rect.insetBy(dx: 1, dy: max(2, (rect.height - rect.width) * 0.5))
            ctx.setStrokeColor(red: CGFloat(fg.r) / 255.0, green: CGFloat(fg.g) / 255.0, blue: CGFloat(fg.b) / 255.0, alpha: 1.0)
            ctx.setLineWidth(1.3)
            ctx.stroke(box)
            ctx.beginPath()
            ctx.move(to: CGPoint(x: box.minX + 2, y: box.midY))
            ctx.addLine(to: CGPoint(x: box.midX, y: box.maxY - 2))
            ctx.addLine(to: CGPoint(x: box.maxX - 2, y: box.minY + 2))
            ctx.strokePath()
        case 0xE042: // CheckboxIndeterminate
            let box = rect.insetBy(dx: 1, dy: max(2, (rect.height - rect.width) * 0.5))
            ctx.setStrokeColor(red: CGFloat(fg.r) / 255.0, green: CGFloat(fg.g) / 255.0, blue: CGFloat(fg.b) / 255.0, alpha: 1.0)
            ctx.setLineWidth(1.3)
            ctx.stroke(box)
            ctx.fill(box.insetBy(dx: 2.5, dy: 2.5))
        case 0xE043: // RadioUnchecked
            let d = min(rect.width, rect.height) - 2
            let circle = CGRect(x: rect.midX - d / 2, y: rect.midY - d / 2, width: d, height: d)
            ctx.setStrokeColor(red: CGFloat(fg.r) / 255.0, green: CGFloat(fg.g) / 255.0, blue: CGFloat(fg.b) / 255.0, alpha: 1.0)
            ctx.setLineWidth(1.2)
            ctx.strokeEllipse(in: circle)
        case 0xE044: // RadioChecked
            let d = min(rect.width, rect.height) - 2
            let circle = CGRect(x: rect.midX - d / 2, y: rect.midY - d / 2, width: d, height: d)
            ctx.setStrokeColor(red: CGFloat(fg.r) / 255.0, green: CGFloat(fg.g) / 255.0, blue: CGFloat(fg.b) / 255.0, alpha: 1.0)
            ctx.setLineWidth(1.2)
            ctx.strokeEllipse(in: circle)
            ctx.fillEllipse(in: circle.insetBy(dx: 2.5, dy: 2.5))
        case 0xE045: // DropdownArrow
            ctx.beginPath()
            ctx.move(to: CGPoint(x: rect.minX + 2, y: rect.midY - 2))
            ctx.addLine(to: CGPoint(x: rect.maxX - 2, y: rect.midY - 2))
            ctx.addLine(to: CGPoint(x: rect.midX, y: rect.midY + 3))
            ctx.closePath()
            ctx.fillPath()
        case 0xE04A: // ButtonShadowRight
            ctx.setFillColor(red: 0, green: 0, blue: 0, alpha: 0.65)
            ctx.fill(CGRect(x: rect.minX, y: rect.midY, width: rect.width * 0.5, height: rect.height * 0.5))
        case 0xE04B: // ButtonShadowBottom
            ctx.setFillColor(red: 0, green: 0, blue: 0, alpha: 0.65)
            ctx.fill(CGRect(x: rect.minX, y: rect.minY, width: rect.width, height: rect.height * 0.5))
        case 0xE04C: // ButtonShadowCorner
            ctx.setFillColor(red: 0, green: 0, blue: 0, alpha: 0.65)
            ctx.fill(CGRect(x: rect.minX, y: rect.minY, width: rect.width * 0.5, height: rect.height * 0.5))
        case 0xE04D, 0xE04E: // OuterBottomShadow, OuterBottomShadowCorner
            ctx.fill(CGRect(x: rect.minX, y: rect.maxY - outerStroke, width: rect.width, height: outerStroke))
            let shadowWidth = cp == 0xE04D ? rect.width : rect.width * 0.5
            ctx.setFillColor(red: 0, green: 0, blue: 0, alpha: 0.65)
            ctx.fill(CGRect(x: rect.minX, y: rect.minY, width: shadowWidth, height: rect.height * 0.5))
        default:
            _ = bg
        }
    }

    /// Renders the keycap that starts at column `from` and returns the column after it.
    /// The cell before a keycap has the button's own background.
    private func drawKeycap(
        _ buffer: UnsafeBufferPointer<F9TextCell>,
        rowStart: Int,
        from: Int,
        cols: Int,
        y: CGFloat,
        rounded: Bool,
        ctx: CGContext
    ) -> Int {
        let cell = buffer[rowStart + from]
        let button = buffer[rowStart + from - 1].bg
        var end = from + 1
        while end < cols, (buffer[rowStart + end].flags & UInt16(F9_CELL_FLAG_KEYCAP)) != 0 {
            end += 1
        }
        let span = CGRect(
            x: CGFloat(from) * cellWidth,
            y: y,
            width: CGFloat(end - from) * cellWidth,
            height: cellHeight
        )
        if !rounded {
            setFill(ctx, button)
            ctx.fill(span)
        }
        let dy = max(2.0, round(cellHeight * (2.0 / 18.0)))
        let cap = span.insetBy(dx: round(cellWidth * 0.35), dy: dy)
        let radius = rounded ? min(max(2.0, cellWidth * 0.32), cap.height * 0.45) : 0
        if !sameColor(cell.bg, button) {
            setFill(ctx, cell.bg)
            ctx.addPath(CGPath(roundedRect: cap, cornerWidth: radius, cornerHeight: radius, transform: nil))
            ctx.fillPath()
            return end
        }
        let edge = cap.insetBy(dx: 0.5, dy: 0.5)
        let edgeRadius = max(0, radius - 0.5)
        ctx.saveGState()
        setStroke(ctx, cell.fg, alpha: 0.6)
        ctx.setLineWidth(1.0)
        ctx.addPath(CGPath(roundedRect: edge, cornerWidth: edgeRadius, cornerHeight: edgeRadius, transform: nil))
        ctx.strokePath()
        ctx.restoreGState()
        return end
    }

    /// Line width of an outer `ChromeStyle::F9` frame.
    private var f9FrameWidth: CGFloat { max(1.2, cellWidth * 0.13) }

    /// Renders the pill that a `ChromeStyle::F9` frame line opens into around a button.
    /// It reaches both ends of `spanRect`, where the line meets it.
    private func drawF9Bead(in spanRect: CGRect, fill: F9RgbColor, outline: F9RgbColor, ctx: CGContext) {
        setFill(ctx, fill)
        ctx.fill(spanRect)
        let dy = max(1.0, round(cellHeight * (1.0 / 18.0)))
        let edge = spanRect.insetBy(dx: f9FrameWidth * 0.5, dy: dy + f9FrameWidth * 0.5)
        guard edge.width > edge.height, edge.height > 1.0 else { return }
        let radius = edge.height * 0.5
        ctx.saveGState()
        setStroke(ctx, outline)
        ctx.setLineWidth(f9FrameWidth)
        ctx.addPath(CGPath(roundedRect: edge, cornerWidth: radius, cornerHeight: radius, transform: nil))
        ctx.strokePath()
        ctx.restoreGState()
    }

    /// Renders rounded pill surfaces for `ChromeStyle::F9` buttons, keybar slots, and captions.
    private func drawF9Surface(
        in spanRect: CGRect,
        backdrop: F9RgbColor,
        surfaceBg: F9RgbColor,
        surfaceFg: F9RgbColor,
        isButton: Bool,
        isFocused: Bool,
        ctx: CGContext
    ) {
        setFill(ctx, backdrop)
        ctx.fill(spanRect)

        let pill: CGRect
        if isButton {
            let dx = max(1.0, round(cellWidth * 0.10))
            let dy = max(1.0, round(cellHeight * (1.0 / 18.0)))
            pill = spanRect.insetBy(dx: dx, dy: dy)
        } else {
            let dy = max(1.5, round(cellHeight * (2.0 / 18.0)))
            pill = CGRect(
                x: spanRect.minX,
                y: spanRect.minY + dy,
                width: spanRect.width,
                height: max(2.0, spanRect.height - 2.0 * dy)
            )
        }
        guard pill.width > 1.0, pill.height > 1.0 else { return }
        let radius = min(max(2.5, cellWidth * 0.40), min(pill.width, pill.height) * 0.45)

        let fillPath = CGPath(roundedRect: pill, cornerWidth: radius, cornerHeight: radius, transform: nil)
        setFill(ctx, surfaceBg)
        ctx.addPath(fillPath)
        ctx.fillPath()

        if isButton {
            if isFocused {
                let focusW = max(1.25, cellWidth * 0.15)
                let strokeRect = pill.insetBy(dx: focusW * 0.5, dy: focusW * 0.5)
                let strokeR = max(1.0, radius - focusW * 0.5)
                let strokePath = CGPath(roundedRect: strokeRect, cornerWidth: strokeR, cornerHeight: strokeR, transform: nil)
                ctx.saveGState()
                setStroke(ctx, surfaceFg, alpha: 0.85)
                ctx.setLineWidth(focusW)
                ctx.addPath(strokePath)
                ctx.strokePath()
                ctx.restoreGState()
            } else if sameColor(surfaceBg, backdrop) {
                let borderW: CGFloat = 1.0
                let strokeRect = pill.insetBy(dx: borderW * 0.5, dy: borderW * 0.5)
                let strokeR = max(1.0, radius - borderW * 0.5)
                let strokePath = CGPath(roundedRect: strokeRect, cornerWidth: strokeR, cornerHeight: strokeR, transform: nil)
                ctx.saveGState()
                setStroke(ctx, surfaceFg, alpha: 0.42)
                ctx.setLineWidth(borderW)
                ctx.addPath(strokePath)
                ctx.strokePath()
                ctx.restoreGState()
            }
        }
    }

    /// Renders `ChromeStyle::F9` single-rail rounded borders, sleek scrollbars, and rounded controls.
    private func drawF9ChromeGlyph(
        _ cp: UInt32,
        in rect: CGRect,
        fg: F9RgbColor,
        bg: F9RgbColor,
        ctx: CGContext
    ) {
        let outerW = f9FrameWidth
        let innerW = max(1.0, cellWidth * 0.10)
        let cx = rect.midX
        let cy = rect.midY
        let outerR = min(cellWidth * 0.44, cellHeight * 0.44)
        let innerR = min(cellWidth * 0.34, cellHeight * 0.34)

        ctx.saveGState()
        setStroke(ctx, fg)
        setFill(ctx, fg)
        ctx.setLineCap(.butt)
        ctx.setLineJoin(.round)

        switch cp {
        // Outer rounded single-rail box (centered in-cell stroke matching F9 Golden)
        case 0xE000: // OuterTopLeft
            ctx.setLineWidth(outerW)
            ctx.beginPath()
            ctx.move(to: CGPoint(x: cx, y: rect.maxY))
            ctx.addArc(tangent1End: CGPoint(x: cx, y: cy), tangent2End: CGPoint(x: rect.maxX, y: cy), radius: outerR)
            ctx.addLine(to: CGPoint(x: rect.maxX, y: cy))
            ctx.strokePath()
        case 0xE001: // OuterTopRight
            ctx.setLineWidth(outerW)
            ctx.beginPath()
            ctx.move(to: CGPoint(x: rect.minX, y: cy))
            ctx.addArc(tangent1End: CGPoint(x: cx, y: cy), tangent2End: CGPoint(x: cx, y: rect.maxY), radius: outerR)
            ctx.addLine(to: CGPoint(x: cx, y: rect.maxY))
            ctx.strokePath()
        case 0xE002: // OuterBottomLeft
            ctx.setLineWidth(outerW)
            ctx.beginPath()
            ctx.move(to: CGPoint(x: cx, y: rect.minY))
            ctx.addArc(tangent1End: CGPoint(x: cx, y: cy), tangent2End: CGPoint(x: rect.maxX, y: cy), radius: outerR)
            ctx.addLine(to: CGPoint(x: rect.maxX, y: cy))
            ctx.strokePath()
        case 0xE003: // OuterBottomRight
            ctx.setLineWidth(outerW)
            ctx.beginPath()
            ctx.move(to: CGPoint(x: rect.minX, y: cy))
            ctx.addArc(tangent1End: CGPoint(x: cx, y: cy), tangent2End: CGPoint(x: cx, y: rect.minY), radius: outerR)
            ctx.addLine(to: CGPoint(x: cx, y: rect.minY))
            ctx.strokePath()
        case 0xE004, 0xE005: // OuterTop, OuterBottom
            ctx.setLineWidth(outerW)
            ctx.beginPath()
            ctx.move(to: CGPoint(x: rect.minX, y: cy))
            ctx.addLine(to: CGPoint(x: rect.maxX, y: cy))
            ctx.strokePath()
        case 0xE006, 0xE007: // OuterLeft, OuterRight
            ctx.setLineWidth(outerW)
            ctx.beginPath()
            ctx.move(to: CGPoint(x: cx, y: rect.minY))
            ctx.addLine(to: CGPoint(x: cx, y: rect.maxY))
            ctx.strokePath()
        case 0xE009: // OuterTeeLeft
            ctx.setLineWidth(outerW)
            ctx.beginPath()
            ctx.move(to: CGPoint(x: cx, y: rect.minY))
            ctx.addLine(to: CGPoint(x: cx, y: rect.maxY))
            ctx.strokePath()
            ctx.setLineWidth(innerW)
            ctx.beginPath()
            ctx.move(to: CGPoint(x: cx, y: cy))
            ctx.addLine(to: CGPoint(x: rect.maxX, y: cy))
            ctx.strokePath()
        case 0xE00A: // OuterTeeRight
            ctx.setLineWidth(outerW)
            ctx.beginPath()
            ctx.move(to: CGPoint(x: cx, y: rect.minY))
            ctx.addLine(to: CGPoint(x: cx, y: rect.maxY))
            ctx.strokePath()
            ctx.setLineWidth(innerW)
            ctx.beginPath()
            ctx.move(to: CGPoint(x: rect.minX, y: cy))
            ctx.addLine(to: CGPoint(x: cx, y: cy))
            ctx.strokePath()
        case 0xE00B: // OuterTeeTop
            ctx.setLineWidth(outerW)
            ctx.beginPath()
            ctx.move(to: CGPoint(x: rect.minX, y: cy))
            ctx.addLine(to: CGPoint(x: rect.maxX, y: cy))
            ctx.strokePath()
            ctx.setLineWidth(innerW)
            ctx.beginPath()
            ctx.move(to: CGPoint(x: cx, y: cy))
            ctx.addLine(to: CGPoint(x: cx, y: rect.maxY))
            ctx.strokePath()
        case 0xE00C: // OuterTeeBottom
            ctx.setLineWidth(outerW)
            ctx.beginPath()
            ctx.move(to: CGPoint(x: rect.minX, y: cy))
            ctx.addLine(to: CGPoint(x: rect.maxX, y: cy))
            ctx.strokePath()
            ctx.setLineWidth(innerW)
            ctx.beginPath()
            ctx.move(to: CGPoint(x: cx, y: rect.minY))
            ctx.addLine(to: CGPoint(x: cx, y: cy))
            ctx.strokePath()

        // Inner rounded boxes & crisp 1px separators
        case 0xE020: // InnerTopLeft
            ctx.setLineWidth(innerW)
            ctx.beginPath()
            ctx.move(to: CGPoint(x: cx, y: rect.maxY))
            ctx.addArc(tangent1End: CGPoint(x: cx, y: cy), tangent2End: CGPoint(x: rect.maxX, y: cy), radius: innerR)
            ctx.addLine(to: CGPoint(x: rect.maxX, y: cy))
            ctx.strokePath()
        case 0xE021: // InnerTopRight
            ctx.setLineWidth(innerW)
            ctx.beginPath()
            ctx.move(to: CGPoint(x: rect.minX, y: cy))
            ctx.addArc(tangent1End: CGPoint(x: cx, y: cy), tangent2End: CGPoint(x: cx, y: rect.maxY), radius: innerR)
            ctx.addLine(to: CGPoint(x: cx, y: rect.maxY))
            ctx.strokePath()
        case 0xE022: // InnerBottomLeft
            ctx.setLineWidth(innerW)
            ctx.beginPath()
            ctx.move(to: CGPoint(x: cx, y: rect.minY))
            ctx.addArc(tangent1End: CGPoint(x: cx, y: cy), tangent2End: CGPoint(x: rect.maxX, y: cy), radius: innerR)
            ctx.addLine(to: CGPoint(x: rect.maxX, y: cy))
            ctx.strokePath()
        case 0xE023: // InnerBottomRight
            ctx.setLineWidth(innerW)
            ctx.beginPath()
            ctx.move(to: CGPoint(x: rect.minX, y: cy))
            ctx.addArc(tangent1End: CGPoint(x: cx, y: cy), tangent2End: CGPoint(x: cx, y: rect.minY), radius: innerR)
            ctx.addLine(to: CGPoint(x: cx, y: rect.minY))
            ctx.strokePath()
        case 0xE024: // InnerHoriz
            ctx.setLineWidth(innerW)
            ctx.beginPath()
            ctx.move(to: CGPoint(x: rect.minX, y: cy))
            ctx.addLine(to: CGPoint(x: rect.maxX, y: cy))
            ctx.strokePath()
        case 0xE025: // InnerVert
            ctx.setLineWidth(innerW)
            ctx.beginPath()
            ctx.move(to: CGPoint(x: cx, y: rect.minY))
            ctx.addLine(to: CGPoint(x: cx, y: rect.maxY))
            ctx.strokePath()
        case 0xE026: // InnerTeeLeft
            ctx.setLineWidth(innerW)
            ctx.beginPath()
            ctx.move(to: CGPoint(x: cx, y: rect.minY))
            ctx.addLine(to: CGPoint(x: cx, y: rect.maxY))
            ctx.move(to: CGPoint(x: cx, y: cy))
            ctx.addLine(to: CGPoint(x: rect.maxX, y: cy))
            ctx.strokePath()
        case 0xE027: // InnerTeeRight
            ctx.setLineWidth(innerW)
            ctx.beginPath()
            ctx.move(to: CGPoint(x: cx, y: rect.minY))
            ctx.addLine(to: CGPoint(x: cx, y: rect.maxY))
            ctx.move(to: CGPoint(x: rect.minX, y: cy))
            ctx.addLine(to: CGPoint(x: cx, y: cy))
            ctx.strokePath()
        case 0xE028: // InnerTeeTop
            ctx.setLineWidth(innerW)
            ctx.beginPath()
            ctx.move(to: CGPoint(x: rect.minX, y: cy))
            ctx.addLine(to: CGPoint(x: rect.maxX, y: cy))
            ctx.move(to: CGPoint(x: cx, y: cy))
            ctx.addLine(to: CGPoint(x: cx, y: rect.maxY))
            ctx.strokePath()
        case 0xE029: // InnerTeeBottom
            ctx.setLineWidth(innerW)
            ctx.beginPath()
            ctx.move(to: CGPoint(x: rect.minX, y: cy))
            ctx.addLine(to: CGPoint(x: rect.maxX, y: cy))
            ctx.move(to: CGPoint(x: cx, y: rect.minY))
            ctx.addLine(to: CGPoint(x: cx, y: cy))
            ctx.strokePath()
        case 0xE02A: // InnerCross
            ctx.setLineWidth(innerW)
            ctx.beginPath()
            ctx.move(to: CGPoint(x: rect.minX, y: cy))
            ctx.addLine(to: CGPoint(x: rect.maxX, y: cy))
            ctx.move(to: CGPoint(x: cx, y: rect.minY))
            ctx.addLine(to: CGPoint(x: cx, y: rect.maxY))
            ctx.strokePath()

        // Sleek 4px rounded scrollbars (matching F9 Golden 1-column track & thumb)
        case 0xE030: // ScrollTrackVert
            let trackW = max(3.0, round(cellWidth * 0.40))
            let trackRect = CGRect(x: cx - trackW * 0.5, y: rect.minY, width: trackW, height: rect.height)
            ctx.setFillColor(red: CGFloat(fg.r) / 255.0, green: CGFloat(fg.g) / 255.0, blue: CGFloat(fg.b) / 255.0, alpha: 0.24)
            ctx.fill(trackRect)
        case 0xE031: // ScrollThumbVert
            let thumbW = max(3.0, round(cellWidth * 0.40))
            let thumbRect = CGRect(x: cx - thumbW * 0.5, y: rect.minY + 0.5, width: thumbW, height: max(2.0, rect.height - 1.0))
            let r = min(thumbW * 0.5, thumbRect.height * 0.5)
            let path = CGPath(roundedRect: thumbRect, cornerWidth: r, cornerHeight: r, transform: nil)
            ctx.addPath(path)
            ctx.fillPath()
        case 0xE032: // ScrollArrowUp
            ctx.setLineWidth(max(1.2, cellWidth * 0.13))
            ctx.setLineCap(.round)
            let dx = min(3.0, rect.width * 0.28)
            let dy = min(2.5, rect.height * 0.14)
            ctx.beginPath()
            ctx.move(to: CGPoint(x: cx - dx, y: cy + dy))
            ctx.addLine(to: CGPoint(x: cx, y: cy - dy))
            ctx.addLine(to: CGPoint(x: cx + dx, y: cy + dy))
            ctx.strokePath()
        case 0xE033: // ScrollArrowDown
            ctx.setLineWidth(max(1.2, cellWidth * 0.13))
            ctx.setLineCap(.round)
            let dx = min(3.0, rect.width * 0.28)
            let dy = min(2.5, rect.height * 0.14)
            ctx.beginPath()
            ctx.move(to: CGPoint(x: cx - dx, y: cy - dy))
            ctx.addLine(to: CGPoint(x: cx, y: cy + dy))
            ctx.addLine(to: CGPoint(x: cx + dx, y: cy - dy))
            ctx.strokePath()
        case 0xE034: // ScrollTrackHoriz
            let trackH = max(3.0, round(cellHeight * 0.22))
            let trackRect = CGRect(x: rect.minX, y: cy - trackH * 0.5, width: rect.width, height: trackH)
            ctx.setFillColor(red: CGFloat(fg.r) / 255.0, green: CGFloat(fg.g) / 255.0, blue: CGFloat(fg.b) / 255.0, alpha: 0.24)
            ctx.fill(trackRect)
        case 0xE035: // ScrollThumbHoriz
            let thumbH = max(3.0, round(cellHeight * 0.22))
            let thumbRect = CGRect(x: rect.minX + 0.5, y: cy - thumbH * 0.5, width: max(2.0, rect.width - 1.0), height: thumbH)
            let r = min(thumbH * 0.5, thumbRect.width * 0.5)
            let path = CGPath(roundedRect: thumbRect, cornerWidth: r, cornerHeight: r, transform: nil)
            ctx.addPath(path)
            ctx.fillPath()
        case 0xE036: // ScrollArrowLeft
            ctx.setLineWidth(max(1.2, cellWidth * 0.13))
            ctx.setLineCap(.round)
            let dx = min(2.5, rect.width * 0.24)
            let dy = min(3.0, rect.height * 0.18)
            ctx.beginPath()
            ctx.move(to: CGPoint(x: cx + dx, y: cy - dy))
            ctx.addLine(to: CGPoint(x: cx - dx, y: cy))
            ctx.addLine(to: CGPoint(x: cx + dx, y: cy + dy))
            ctx.strokePath()
        case 0xE037: // ScrollArrowRight
            ctx.setLineWidth(max(1.2, cellWidth * 0.13))
            ctx.setLineCap(.round)
            let dx = min(2.5, rect.width * 0.24)
            let dy = min(3.0, rect.height * 0.18)
            ctx.beginPath()
            ctx.move(to: CGPoint(x: cx - dx, y: cy - dy))
            ctx.addLine(to: CGPoint(x: cx + dx, y: cy))
            ctx.addLine(to: CGPoint(x: cx - dx, y: cy + dy))
            ctx.strokePath()

        // Rounded checkboxes, radio buttons, and dropdown chevron
        case 0xE040: // CheckboxUnchecked
            let side = min(rect.width, rect.height) - 1.0
            let box = CGRect(x: cx - side * 0.5, y: cy - side * 0.5, width: side, height: side)
            let r = min(max(2.0, cellWidth * 0.20), side * 0.35)
            let path = CGPath(roundedRect: box, cornerWidth: r, cornerHeight: r, transform: nil)
            ctx.setLineWidth(1.2)
            ctx.addPath(path)
            ctx.strokePath()
        case 0xE041: // CheckboxChecked
            let side = min(rect.width, rect.height) - 1.0
            let box = CGRect(x: cx - side * 0.5, y: cy - side * 0.5, width: side, height: side)
            let r = min(max(2.0, cellWidth * 0.20), side * 0.35)
            let path = CGPath(roundedRect: box, cornerWidth: r, cornerHeight: r, transform: nil)
            ctx.addPath(path)
            ctx.fillPath()
            setStroke(ctx, bg)
            ctx.setLineWidth(1.4)
            ctx.setLineCap(.round)
            ctx.beginPath()
            ctx.move(to: CGPoint(x: box.minX + side * 0.22, y: box.midY))
            ctx.addLine(to: CGPoint(x: box.minX + side * 0.44, y: box.maxY - side * 0.24))
            ctx.addLine(to: CGPoint(x: box.maxX - side * 0.20, y: box.minY + side * 0.26))
            ctx.strokePath()
        case 0xE042: // CheckboxIndeterminate
            let side = min(rect.width, rect.height) - 1.0
            let box = CGRect(x: cx - side * 0.5, y: cy - side * 0.5, width: side, height: side)
            let r = min(max(2.0, cellWidth * 0.20), side * 0.35)
            let path = CGPath(roundedRect: box, cornerWidth: r, cornerHeight: r, transform: nil)
            ctx.setLineWidth(1.2)
            ctx.addPath(path)
            ctx.strokePath()
            ctx.setLineWidth(1.5)
            ctx.setLineCap(.round)
            ctx.beginPath()
            ctx.move(to: CGPoint(x: box.minX + side * 0.24, y: box.midY))
            ctx.addLine(to: CGPoint(x: box.maxX - side * 0.24, y: box.midY))
            ctx.strokePath()
        case 0xE043: // RadioUnchecked
            let d = min(rect.width, rect.height) - 2.0
            let circle = CGRect(x: cx - d * 0.5, y: cy - d * 0.5, width: d, height: d)
            ctx.setLineWidth(1.2)
            ctx.strokeEllipse(in: circle)
        case 0xE044: // RadioChecked
            let d = min(rect.width, rect.height) - 2.0
            let circle = CGRect(x: cx - d * 0.5, y: cy - d * 0.5, width: d, height: d)
            ctx.setLineWidth(1.2)
            ctx.strokeEllipse(in: circle)
            ctx.fillEllipse(in: circle.insetBy(dx: 2.4, dy: 2.4))
        case 0xE045: // DropdownArrow
            ctx.setLineWidth(max(1.2, cellWidth * 0.13))
            ctx.setLineCap(.round)
            let dx = min(3.0, rect.width * 0.28)
            let dy = min(2.2, rect.height * 0.13)
            ctx.beginPath()
            ctx.move(to: CGPoint(x: cx - dx, y: cy - dy))
            ctx.addLine(to: CGPoint(x: cx, y: cy + dy))
            ctx.addLine(to: CGPoint(x: cx + dx, y: cy - dy))
            ctx.strokePath()
        default:
            _ = bg
        }

        ctx.restoreGState()
    }

    @inline(__always)
    private func sameColor(_ a: F9RgbColor, _ b: F9RgbColor) -> Bool {
        a.r == b.r && a.g == b.g && a.b == b.b && a.a == b.a
    }

    @inline(__always)
    private func setFill(_ ctx: CGContext, _ c: F9RgbColor) {
        ctx.setFillColor(
            red: CGFloat(c.r) / 255.0,
            green: CGFloat(c.g) / 255.0,
            blue: CGFloat(c.b) / 255.0,
            alpha: CGFloat(c.a) / 255.0
        )
    }

    @inline(__always)
    private func setStroke(_ ctx: CGContext, _ c: F9RgbColor, alpha: CGFloat = 1.0) {
        ctx.setStrokeColor(
            red: CGFloat(c.r) / 255.0,
            green: CGFloat(c.g) / 255.0,
            blue: CGFloat(c.b) / 255.0,
            alpha: (CGFloat(c.a) / 255.0) * alpha
        )
    }
}

// MARK: - macOS Key Translation & Modifier Helpers

/// Pure, unit-testable macOS AppKit-to-F9 keyboard translator supporting:
/// - `Insert` (`kVK_Help` / `114`, `NSInsertFunctionKey`, `NSHelpFunctionKey`), `F1`–`F20`, and `KeypadClear`
/// - Distinct numpad key codes (`Num 0..9`, `Num +`, `Num -`, `Num *`, `Num /`, `Num .`, `Num =`)
/// - Apple PUA function-key scalar filtering (`U+F700..=U+F8FF`)
/// - Physical `kVK_ANSI_*` scan-code mapping for layout-independent `Ctrl+`/`Alt+`/`Cmd+` chords
/// - Left vs Right `Control` and `Option` (`AltGr`) device-flag decoding
public enum F9KeyTranslator {
    // Device-dependent modifier masks from <IOKit/hidsystem/IOLLEvent.h>
    public static let deviceLeftControlMask: UInt = 0x0000_0001
    public static let deviceRightControlMask: UInt = 0x0000_2000
    public static let deviceLeftOptionMask: UInt = 0x0000_0020
    public static let deviceRightOptionMask: UInt = 0x0000_0040

    public static func isAppleFunctionKeyScalar(_ scalar: UInt32) -> Bool {
        scalar >= 0xF700 && scalar <= 0xF8FF
    }

    public static func encodeModifiers(_ flags: NSEvent.ModifierFlags) -> UInt8 {
        var bits: UInt8 = 0
        let raw = flags.rawValue
        if flags.contains(.shift) { bits |= UInt8(F9_MOD_SHIFT) }
        if flags.contains(.command) { bits |= UInt8(F9_MOD_COMMAND) }

        if flags.contains(.control) {
            let rightCtrl = (raw & deviceRightControlMask) != 0
            let leftCtrl = (raw & deviceLeftControlMask) != 0 || !rightCtrl
            if leftCtrl { bits |= UInt8(F9_MOD_CONTROL) }
            if rightCtrl { bits |= UInt8(F9_MOD_RIGHT_CONTROL) }
        }

        if flags.contains(.option) {
            let rightOpt = (raw & deviceRightOptionMask) != 0
            let leftOpt = (raw & deviceLeftOptionMask) != 0 || !rightOpt
            if leftOpt { bits |= UInt8(F9_MOD_OPTION) }
            if rightOpt { bits |= UInt8(F9_MOD_RIGHT_OPTION) }
        }
        return bits
    }

    /// Maps macOS hardware `keyCode` (and optional Unicode scalar) to non-text / keypad F9 key events.
    public static func mapSpecialKey(keyCode: UInt16, scalar: UInt32? = nil) -> (kind: UInt32, codepoint: UInt32)? {
        if let scalar {
            switch scalar {
            case UInt32(NSHomeFunctionKey): return (F9_KEY_HOME, 0)
            case UInt32(NSEndFunctionKey): return (F9_KEY_END, 0)
            case UInt32(NSPageUpFunctionKey): return (F9_KEY_PAGE_UP, 0)
            case UInt32(NSPageDownFunctionKey): return (F9_KEY_PAGE_DOWN, 0)
            default: break
            }
        }
        switch keyCode {
        case 36, 76: return (F9_KEY_ENTER, 0)
        case 53: return (F9_KEY_ESCAPE, 0)
        case 51: return (F9_KEY_BACKSPACE, 0)
        case 117: return (F9_KEY_DELETE, 0)
        case 114: return (F9_KEY_INSERT, 0) // kVK_Help (PC/external Insert key on macOS)
        case 48: return (F9_KEY_TAB, 0)
        case 126: return (F9_KEY_UP, 0)
        case 125: return (F9_KEY_DOWN, 0)
        case 123: return (F9_KEY_LEFT, 0)
        case 124: return (F9_KEY_RIGHT, 0)
        case 115: return (F9_KEY_HOME, 0)
        case 119: return (F9_KEY_END, 0)
        case 116: return (F9_KEY_PAGE_UP, 0)
        case 121: return (F9_KEY_PAGE_DOWN, 0)
        case 122: return (F9_KEY_FUNCTION, 1)
        case 120: return (F9_KEY_FUNCTION, 2)
        case 99:  return (F9_KEY_FUNCTION, 3)
        case 118: return (F9_KEY_FUNCTION, 4)
        case 96:  return (F9_KEY_FUNCTION, 5)
        case 97:  return (F9_KEY_FUNCTION, 6)
        case 98:  return (F9_KEY_FUNCTION, 7)
        case 100: return (F9_KEY_FUNCTION, 8)
        case 101: return (F9_KEY_FUNCTION, 9)
        case 109: return (F9_KEY_FUNCTION, 10)
        case 103: return (F9_KEY_FUNCTION, 11)
        case 111: return (F9_KEY_FUNCTION, 12)
        case 105: return (F9_KEY_FUNCTION, 13)
        case 107: return (F9_KEY_FUNCTION, 14)
        case 113: return (F9_KEY_FUNCTION, 15)
        case 106: return (F9_KEY_FUNCTION, 16)
        case 64:  return (F9_KEY_FUNCTION, 17)
        case 79:  return (F9_KEY_FUNCTION, 18)
        case 80:  return (F9_KEY_FUNCTION, 19)
        case 90:  return (F9_KEY_FUNCTION, 20)
        case 71:  return (F9_KEY_KEYPAD_CLEAR, 0)
        case 82:  return (F9_KEY_KEYPAD_DIGIT, 0)
        case 83:  return (F9_KEY_KEYPAD_DIGIT, 1)
        case 84:  return (F9_KEY_KEYPAD_DIGIT, 2)
        case 85:  return (F9_KEY_KEYPAD_DIGIT, 3)
        case 86:  return (F9_KEY_KEYPAD_DIGIT, 4)
        case 87:  return (F9_KEY_KEYPAD_DIGIT, 5)
        case 88:  return (F9_KEY_KEYPAD_DIGIT, 6)
        case 89:  return (F9_KEY_KEYPAD_DIGIT, 7)
        case 91:  return (F9_KEY_KEYPAD_DIGIT, 8)
        case 92:  return (F9_KEY_KEYPAD_DIGIT, 9)
        case 67:  return (F9_KEY_KEYPAD_MULTIPLY, 0)
        case 69:  return (F9_KEY_KEYPAD_PLUS, 0)
        case 75:  return (F9_KEY_KEYPAD_DIVIDE, 0)
        case 78:  return (F9_KEY_KEYPAD_MINUS, 0)
        case 65:  return (F9_KEY_KEYPAD_DECIMAL, 0)
        case 81:  return (F9_KEY_KEYPAD_EQUALS, 0)
        default: break
        }
        if let sc = scalar {
            if sc == 0xF727 || sc == 0xF746 { // NSInsertFunctionKey / NSHelpFunctionKey
                return (F9_KEY_INSERT, 0)
            }
        }
        return nil
    }

    /// Maps physical ANSI hardware `keyCode` to lowercase ASCII scalar so `Ctrl+`, `Left Option+`,
    /// and `Cmd+` shortcuts work identically on non-Latin keyboard layouts (Cyrillic, Greek, etc.).
    public static func physicalAnsiScalar(for keyCode: UInt16) -> UInt32? {
        let ascii: Character?
        switch keyCode {
        case 0:  ascii = "a"
        case 1:  ascii = "s"
        case 2:  ascii = "d"
        case 3:  ascii = "f"
        case 4:  ascii = "h"
        case 5:  ascii = "g"
        case 6:  ascii = "z"
        case 7:  ascii = "x"
        case 8:  ascii = "c"
        case 9:  ascii = "v"
        case 11: ascii = "b"
        case 12: ascii = "q"
        case 13: ascii = "w"
        case 14: ascii = "e"
        case 15: ascii = "r"
        case 16: ascii = "y"
        case 17: ascii = "t"
        case 18: ascii = "1"
        case 19: ascii = "2"
        case 20: ascii = "3"
        case 21: ascii = "4"
        case 22: ascii = "6"
        case 23: ascii = "5"
        case 24: ascii = "="
        case 25: ascii = "9"
        case 26: ascii = "7"
        case 27: ascii = "-"
        case 28: ascii = "8"
        case 29: ascii = "0"
        case 30: ascii = "]"
        case 31: ascii = "o"
        case 32: ascii = "u"
        case 33: ascii = "["
        case 34: ascii = "i"
        case 35: ascii = "p"
        case 37: ascii = "l"
        case 38: ascii = "j"
        case 39: ascii = "'"
        case 40: ascii = "k"
        case 41: ascii = ";"
        case 42: ascii = "\\"
        case 43: ascii = ","
        case 44: ascii = "/"
        case 45: ascii = "n"
        case 46: ascii = "m"
        case 47: ascii = "."
        case 49: ascii = " "
        case 50: ascii = "`"
        default: ascii = nil
        }
        return ascii?.unicodeScalars.first?.value
    }

    /// Resolves the layout-independent character scalar for a shortcut chord (`Ctrl+`/`Left Option+`/`Cmd+`).
    public static func shortcutScalar(keyCode: UInt16, charactersIgnoringModifiers: String?) -> UInt32? {
        if let physical = physicalAnsiScalar(for: keyCode) {
            return physical
        }
        if let sc = charactersIgnoringModifiers?.unicodeScalars.first?.value,
           !isAppleFunctionKeyScalar(sc) {
            return sc
        }
        return nil
    }

    /// Resolves a `Left Option+` chord: punctuation follows the keyboard layout and Shift, and any
    /// other key resolves as a shortcut.
    public static func optionScalar(keyCode: UInt16, charactersIgnoringModifiers: String?) -> UInt32? {
        if let sc = charactersIgnoringModifiers?.unicodeScalars.first,
           sc.isASCII, sc.value > 0x20, sc.value != 0x7F,
           !CharacterSet.alphanumerics.contains(sc) {
            return sc.value
        }
        return shortcutScalar(keyCode: keyCode, charactersIgnoringModifiers: charactersIgnoringModifiers)
    }

    /// Returns `true` when `keyDown` should bypass macOS IME (`interpretKeyEvents`) and dispatch directly
    /// to Rust (special keys, `Control` chords, or `Left Option` chords; `Right Option` alone stays in
    /// IME for international `AltGr` character composition).
    public static func shouldBypassIME(
        keyCode: UInt16,
        scalar: UInt32?,
        modifiers: UInt8,
        hasMarkedText: Bool,
        optionTypesText: Bool = false
    ) -> Bool {
        if mapSpecialKey(keyCode: keyCode, scalar: scalar) != nil {
            return true
        }
        if hasMarkedText {
            return false
        }
        let hasCtrl = (modifiers & (UInt8(F9_MOD_CONTROL) | UInt8(F9_MOD_RIGHT_CONTROL))) != 0
        let hasLeftOpt = (modifiers & UInt8(F9_MOD_OPTION)) != 0
        let hasCmd = (modifiers & UInt8(F9_MOD_COMMAND)) != 0
        return hasCtrl || (hasLeftOpt && !optionTypesText) || hasCmd
    }
}

// MARK: - Production NSView + NSTextInputClient

public final class F9ConsoleView: NSView, NSTextInputClient {
    public let renderer: F9ConsoleRenderer
    private var runtime: OpaquePointer?
    private var optionTapTracker = OptionTapTracker()
    private var commandKeysDown: Set<UInt16> = []
    private var quickEditSelection: QuickEditSelection?
    private var quickEditGesture: QuickEditGesture?
    private var pointer: (col: Int, row: Int)?
    private var markedTextStorage = ""
    private var markedSelectedRange = NSRange(location: 0, length: 0)
    private var handledByIME = false

    public init(runtime: OpaquePointer, cols: Int, rows: Int, fontName: String = "Menlo", fontSize: CGFloat = 15.0) {
        self.renderer = F9ConsoleRenderer(fontName: fontName, fontSize: fontSize)
        self.runtime = runtime
        let size = renderer.pixelSize(cols: cols, rows: rows)
        super.init(frame: NSRect(origin: .zero, size: size))
        addTrackingArea(NSTrackingArea(
            rect: .zero,
            options: [.mouseMoved, .mouseEnteredAndExited, .activeInKeyWindow, .inVisibleRect],
            owner: self
        ))
    }

    /// Detaches the underlying Rust `F9Runtime` pointer before shutdown so AppKit
    /// teardown callbacks (e.g. `setFrameSize(_:)` during window close) never touch freed memory.
    public func detachRuntime() {
        runtime = nil
    }

    /// Resets transient keyboard/modifier tracking when the window loses focus
    /// so `Cmd+Tab` away while holding `Option` cannot trigger a spurious Option-tap on return.
    public func resetInputStateOnFocusLoss() {
        optionTapTracker.cancelPending()
        commandKeysDown.removeAll(keepingCapacity: true)
        if quickEditGesture != nil {
            quickEditGesture = nil
            quickEditSelection = nil
            needsDisplay = true
        }
        if let runtime = runtime {
            _ = f9_runtime_focus_changed(runtime, false)
            needsDisplay = true
        }
    }

    public func notifyFocusGained() {
        if let runtime = runtime {
            _ = f9_runtime_focus_changed(runtime, true)
            _ = f9_runtime_modifiers_changed(runtime, encodeModifiers(NSEvent.modifierFlags))
            needsDisplay = true
        }
    }

    @available(*, unavailable)
    required init?(coder: NSCoder) {
        fatalError("init(coder:) is unavailable")
    }

    public override var isFlipped: Bool { true }
    public override var acceptsFirstResponder: Bool { true }

    public override func resignFirstResponder() -> Bool {
        resetInputStateOnFocusLoss()
        return super.resignFirstResponder()
    }

    /// Synchronizes bundled theme fonts, `pixel_art_scaling`, and custom PNG/SVG glyph assets from Rust.
    public func syncThemeAssets(keepingZoom: Bool = false) {
        guard let runtime = runtime else { return }
        let needed = f9_runtime_active_theme_assets_json(runtime, nil, 0)
        guard needed > 0 else { return }
        var buf = [UInt8](repeating: 0, count: needed)
        let written = buf.withUnsafeMutableBufferPointer { ptr in
            f9_runtime_active_theme_assets_json(runtime, ptr.baseAddress, needed)
        }
        guard written > 0 else { return }
        renderer.applyThemeAssets(jsonData: Data(buf.prefix(written)), keepingZoom: keepingZoom)
        limitWindowSize()
        let dims = renderer.gridDimensions(for: bounds.size)
        f9_runtime_resize(runtime, dims.cols, dims.rows)
        needsDisplay = true
    }

    /// Keeps the window large enough for dialogs. Call it when the window or the font changes.
    func limitWindowSize() {
        guard let window = window else { return }
        var size = renderer.pixelSize(cols: 60, rows: 16)
        if let screen = window.screen ?? NSScreen.main {
            let room = window.contentRect(forFrameRect: screen.visibleFrame).size
            size.width = min(size.width, room.width)
            size.height = min(size.height, room.height)
        }
        window.contentMinSize = size
    }

    /// Live font reload (triggered by `Cmd++` / `Cmd+-` or Settings changes).
    public func reloadFont(name: String, size: CGFloat) {
        renderer.reloadFont(name: name, size: size)
        limitWindowSize()
        guard let runtime = runtime else { return }
        let dims = renderer.gridDimensions(for: bounds.size)
        f9_runtime_resize(runtime, dims.cols, dims.rows)
        needsDisplay = true
    }

    /// Set while measuring how soon a change reaches the screen.
    var onFrameDrawn: ((F9GridView) -> Void)?

    public override func setFrameSize(_ newSize: NSSize) {
        super.setFrameSize(newSize)
        guard let runtime = runtime else { return }
        let dims = renderer.gridDimensions(for: newSize)
        f9_runtime_resize(runtime, dims.cols, dims.rows)
        needsDisplay = true
    }

    public override func draw(_ dirtyRect: NSRect) {
        guard let runtime = runtime, let ctx = NSGraphicsContext.current?.cgContext else { return }
        let view = f9_runtime_grid_view(runtime)
        renderer.render(grid: view, into: ctx, quickEdit: quickEditSelection, pointer: pointer)
        onFrameDrawn?(view)
    }

    // MARK: Keyboard, Option-Tap & Command/Control Separation

    public override func flagsChanged(with event: NSEvent) {
        guard let runtime = runtime else { return }
        _ = f9_runtime_modifiers_changed(runtime, encodeModifiers(event.modifierFlags))
        needsDisplay = true
        if optionTapTracker.handleFlagsChanged(event.modifierFlags) {
            _ = f9_runtime_send_key(runtime, F9_KEY_STANDALONE_OPTION_TAP, 0, 0)
        }
    }

    public override func keyDown(with event: NSEvent) {
        guard let runtime = runtime else { return }
        optionTapTracker.cancelPending()
        let keyCode = event.keyCode
        let isCommand = event.modifierFlags.contains(.command)

        // Prevent ghost repeats when Command is released slightly before the chorded key.
        if event.isARepeat {
            if commandKeysDown.contains(keyCode) {
                return
            }
        } else if isCommand {
            commandKeysDown.insert(keyCode)
        } else {
            commandKeysDown.remove(keyCode)
        }

        let mods = encodeModifiers(event.modifierFlags)
        let rawScalar = event.charactersIgnoringModifiers?.unicodeScalars.first?.value

        // Clear QuickEdit screen-copy overlay on Escape or Cmd+C.
        if quickEditSelection != nil {
            if isCommand, let sc = F9KeyTranslator.shortcutScalar(
                keyCode: keyCode,
                charactersIgnoringModifiers: event.charactersIgnoringModifiers
            ), sc == UInt32(UnicodeScalar("c").value) {
                copy(nil)
                return
            }
            if !isCommand && keyCode == 53 {
                quickEditSelection = nil
                needsDisplay = true
                return
            }
            quickEditSelection = nil
            needsDisplay = true
        }

        // Command chords stay in native macOS AppKit controls or forward explicit macOS text-edit/Open With commands.
        if isCommand {
            if let mapped = F9KeyTranslator.mapSpecialKey(keyCode: keyCode, scalar: rawScalar) {
                if mapped.kind == F9_KEY_LEFT || mapped.kind == F9_KEY_RIGHT
                    || mapped.kind == F9_KEY_UP || mapped.kind == F9_KEY_DOWN
                    || mapped.kind == F9_KEY_BACKSPACE {
                    _ = f9_runtime_send_key(runtime, mapped.kind, mapped.codepoint, mods)
                    needsDisplay = true
                    return
                }
            }
            if let sc = F9KeyTranslator.shortcutScalar(
                keyCode: keyCode,
                charactersIgnoringModifiers: event.charactersIgnoringModifiers
            ) {
                switch sc {
                case UInt32(UnicodeScalar("=").value), UInt32(UnicodeScalar("+").value):
                    reloadFont(name: renderer.fontName, size: renderer.fontSize + 1.0)
                    return
                case UInt32(UnicodeScalar("-").value):
                    reloadFont(name: renderer.fontName, size: renderer.fontSize - 1.0)
                    return
                case UInt32(UnicodeScalar("0").value):
                    reloadFont(name: renderer.fontName, size: 15.0)
                    return
                case UInt32(UnicodeScalar("c").value):
                    copy(nil)
                    return
                case UInt32(UnicodeScalar("v").value):
                    paste(nil)
                    return
                case UInt32(UnicodeScalar("x").value):
                    cut(nil)
                    return
                case UInt32(UnicodeScalar("a").value):
                    selectAll(nil)
                    return
                case UInt32(UnicodeScalar("z").value):
                    if event.modifierFlags.contains(.shift) {
                        redo(nil)
                    } else {
                        undo(nil)
                    }
                    return
                case UInt32(UnicodeScalar("o").value):
                    _ = f9_runtime_send_key(runtime, F9_KEY_CHAR, sc, mods)
                    needsDisplay = true
                    return
                default:
                    break
                }
            }
            super.keyDown(with: event)
            return
        }

        // Special non-text keys (Insert/Help, Arrows, F1..F20, Numpad) bypass IME cleanly.
        if let mapped = F9KeyTranslator.mapSpecialKey(keyCode: keyCode, scalar: rawScalar) {
            var effectiveMods = mods
            // Either Left or Right Option acts as Option on special keys (e.g., Option+F1/F7/F9/Del).
            if (effectiveMods & UInt8(F9_MOD_RIGHT_OPTION)) != 0 {
                effectiveMods |= UInt8(F9_MOD_OPTION)
            }
            _ = f9_runtime_send_key(runtime, mapped.kind, mapped.codepoint, effectiveMods)
            needsDisplay = true
            return
        }

        // Physical Control and Left-Option shortcut chords bypass macOS IME dead keys and use
        // physical ANSI scan codes so shortcuts remain layout-independent (e.g. Cyrillic/Greek).
        if F9KeyTranslator.shouldBypassIME(
            keyCode: keyCode,
            scalar: rawScalar,
            modifiers: mods,
            hasMarkedText: hasMarkedText(),
            optionTypesText: f9_runtime_option_types_text(runtime)
        ) {
            let hasControl = (mods & (UInt8(F9_MOD_CONTROL) | UInt8(F9_MOD_RIGHT_CONTROL))) != 0
            let resolve = hasControl ? F9KeyTranslator.shortcutScalar : F9KeyTranslator.optionScalar
            if let sc = resolve(keyCode, event.charactersIgnoringModifiers) {
                var effectiveMods = mods
                // Ctrl+RightOption+<char> is a Ctrl+Alt shortcut chord (e.g. Ctrl+Alt+\), not AltGr typing.
                if (effectiveMods & UInt8(F9_MOD_CONTROL)) != 0
                    && (effectiveMods & UInt8(F9_MOD_RIGHT_OPTION)) != 0 {
                    effectiveMods |= UInt8(F9_MOD_OPTION)
                }
                _ = f9_runtime_send_key(runtime, F9_KEY_CHAR, sc, effectiveMods)
                needsDisplay = true
            }
            return
        }

        // Route standard typing, Right-Option (AltGr) characters, and IME composition through NSTextInputClient.
        handledByIME = false
        interpretKeyEvents([event])
        if !handledByIME && !hasMarkedText(),
           let scalar = rawScalar,
           !F9KeyTranslator.isAppleFunctionKeyScalar(scalar) {
            _ = f9_runtime_send_key(runtime, F9_KEY_CHAR, scalar, mods)
        }
        needsDisplay = true
    }

    public override func keyUp(with event: NSEvent) {
        optionTapTracker.cancelPending()
        if commandKeysDown.remove(event.keyCode) != nil {
            return
        }
        super.keyUp(with: event)
    }

    // MARK: Mouse Screen Selection (Shift+drag / Ctrl+Shift+drag / unclaimed drag)

    /// Selection gesture in progress; `screen` gestures (Shift or Ctrl+Shift) never reach Rust.
    private struct QuickEditGesture {
        let anchorCol: Int
        let anchorRow: Int
        let screen: Bool
        var blockMode: Bool
    }

    /// The highlighted selection, kept after release until the next key or click.
    public var currentQuickEditSelection: QuickEditSelection? { quickEditSelection }

    /// Receives copied selection text; replace only to keep self-tests off the system clipboard.
    public var quickEditCopySink: (String) -> Void = { _ = F9MacPlatform.setClipboardText($0) }

    public override func mouseDown(with event: NSEvent) {
        let cell = cellPosition(for: event)
        handleLeftMouseDown(col: cell.col, row: cell.row, modifiers: event.modifierFlags, clickCount: event.clickCount)
    }

    public override func mouseMoved(with event: NSEvent) {
        movePointer(to: cellPosition(for: event))
    }

    public override func mouseExited(with event: NSEvent) {
        movePointer(to: nil)
    }

    /// Follows the pointer and returns whether that redraws: only on entering, leaving or
    /// moving along a frame button.
    @discardableResult
    func movePointer(to cell: (col: Int, row: Int)?) -> Bool {
        guard let runtime = runtime else { return false }
        let cell = f9_runtime_mouse_enabled(runtime) ? cell : nil
        let view = f9_runtime_grid_view(runtime)
        let onBead = { (at: (col: Int, row: Int)?) -> Bool in
            guard let at, let cells = view.cells, at.col < Int(view.cols), at.row < Int(view.rows) else {
                return false
            }
            return cells[at.row * Int(view.cols) + at.col].flags & UInt16(F9_CELL_FLAG_F9_BEAD) != 0
        }
        let moved = cell?.col != pointer?.col || cell?.row != pointer?.row
        let redraws = moved && (onBead(cell) || onBead(pointer))
        pointer = cell
        if redraws {
            needsDisplay = true
        }
        return redraws
    }

    public override func mouseDragged(with event: NSEvent) {
        let cell = cellPosition(for: event)
        handleLeftMouseDragged(col: cell.col, row: cell.row, modifiers: event.modifierFlags)
    }

    public override func mouseUp(with event: NSEvent) {
        let cell = cellPosition(for: event)
        handleLeftMouseUp(col: cell.col, row: cell.row, modifiers: event.modifierFlags)
    }

    /// Starts a screen selection for exactly Shift (reading order) or Ctrl+Shift (block);
    /// otherwise forwards the press and starts one when Rust reports the press as unclaimed.
    public func handleLeftMouseDown(col: Int, row: Int, modifiers: NSEvent.ModifierFlags, clickCount: Int) {
        guard let runtime = runtime else { return }
        optionTapTracker.cancelPending()
        quickEditSelection = nil
        quickEditGesture = nil
        needsDisplay = true
        guard f9_runtime_mouse_enabled(runtime) else { return }
        let mods = modifiers.intersection([.shift, .control, .option, .command])
        let inKeybar = f9_runtime_keybar_contains(runtime, UInt16(col), UInt16(row))
        if !inKeybar && (mods == .shift || mods == [.shift, .control]) {
            quickEditGesture = QuickEditGesture(
                anchorCol: col, anchorRow: row, screen: true, blockMode: mods.contains(.control)
            )
            return
        }
        _ = f9_runtime_send_mouse(
            runtime,
            UInt8(clickCount > 1 && !inKeybar ? F9_MOUSE_DOUBLE_CLICK : F9_MOUSE_DOWN),
            UInt16(col),
            UInt16(row),
            0,
            encodeModifiers(modifiers),
            0
        )
        if f9_runtime_take_quick_edit_request(runtime) && clickCount == 1 {
            quickEditGesture = QuickEditGesture(
                anchorCol: col, anchorRow: row, screen: false, blockMode: mods.contains(.option)
            )
        }
    }

    /// Extends the selection; Option switches block mode while dragging an unclaimed selection.
    public func handleLeftMouseDragged(col: Int, row: Int, modifiers: NSEvent.ModifierFlags) {
        guard var gesture = quickEditGesture else { return }
        if !gesture.screen {
            gesture.blockMode = modifiers.contains(.option)
            quickEditGesture = gesture
        }
        if quickEditSelection == nil && col == gesture.anchorCol && row == gesture.anchorRow {
            return
        }
        quickEditSelection = QuickEditSelection(
            anchorCol: gesture.anchorCol,
            anchorRow: gesture.anchorRow,
            currentCol: col,
            currentRow: row,
            blockMode: gesture.blockMode
        )
        needsDisplay = true
    }

    /// Copies a dragged selection on release and keeps it highlighted; a click without a drag copies nothing.
    public func handleLeftMouseUp(col: Int, row: Int, modifiers: NSEvent.ModifierFlags) {
        guard let runtime = runtime else { return }
        if let gesture = quickEditGesture {
            handleLeftMouseDragged(col: col, row: row, modifiers: modifiers)
            quickEditGesture = nil
            if let sel = quickEditSelection {
                copyQuickEditSelection(sel)
            }
            if gesture.screen {
                return
            }
        }
        _ = f9_runtime_send_mouse(
            runtime,
            UInt8(F9_MOUSE_UP),
            UInt16(col),
            UInt16(row),
            0,
            encodeModifiers(modifiers),
            0
        )
        needsDisplay = true
    }

    private func copyQuickEditSelection(_ sel: QuickEditSelection) {
        let copied = extractQuickEditText(sel)
        if !copied.isEmpty {
            quickEditCopySink(copied)
        }
    }

    public override func rightMouseDown(with event: NSEvent) {
        sendMouseButtonEvent(event, kind: UInt8(F9_MOUSE_DOWN), button: 1)
    }

    public override func rightMouseUp(with event: NSEvent) {
        sendMouseButtonEvent(event, kind: UInt8(F9_MOUSE_UP), button: 1)
    }

    public override func otherMouseDown(with event: NSEvent) {
        if event.buttonNumber == 2 {
            sendMouseButtonEvent(event, kind: UInt8(F9_MOUSE_DOWN), button: 2)
        }
    }

    public override func otherMouseUp(with event: NSEvent) {
        if event.buttonNumber == 2 {
            sendMouseButtonEvent(event, kind: UInt8(F9_MOUSE_UP), button: 2)
        }
    }

    private func sendMouseButtonEvent(_ event: NSEvent, kind: UInt8, button: UInt8) {
        guard let runtime = runtime else { return }
        optionTapTracker.cancelPending()
        let cell = cellPosition(for: event)
        _ = f9_runtime_send_mouse(
            runtime,
            kind,
            UInt16(cell.col),
            UInt16(cell.row),
            button,
            encodeModifiers(event.modifierFlags),
            0
        )
        needsDisplay = true
    }

    public override func scrollWheel(with event: NSEvent) {
        guard let runtime = runtime else { return }
        let cell = cellPosition(for: event)
        let delta = Int16(clamping: Int(round(event.scrollingDeltaY)))
        _ = f9_runtime_send_mouse(
            runtime,
            UInt8(F9_MOUSE_SCROLL),
            UInt16(cell.col),
            UInt16(cell.row),
            0,
            encodeModifiers(event.modifierFlags),
            delta
        )
        needsDisplay = true
    }

    @objc public func cut(_ sender: Any?) {
        guard let runtime = runtime else { return }
        _ = f9_runtime_send_key(runtime, F9_KEY_CHAR, UInt32(UnicodeScalar("x").value), UInt8(F9_MOD_COMMAND))
        needsDisplay = true
    }

    @objc public override func selectAll(_ sender: Any?) {
        guard let runtime = runtime else { return }
        _ = f9_runtime_send_key(runtime, F9_KEY_CHAR, UInt32(UnicodeScalar("a").value), UInt8(F9_MOD_COMMAND))
        needsDisplay = true
    }

    @objc public func undo(_ sender: Any?) {
        guard let runtime = runtime else { return }
        _ = f9_runtime_send_key(runtime, F9_KEY_CHAR, UInt32(UnicodeScalar("z").value), UInt8(F9_MOD_COMMAND))
        needsDisplay = true
    }

    @objc public func redo(_ sender: Any?) {
        guard let runtime = runtime else { return }
        _ = f9_runtime_send_key(
            runtime,
            F9_KEY_CHAR,
            UInt32(UnicodeScalar("z").value),
            UInt8(F9_MOD_COMMAND | F9_MOD_SHIFT)
        )
        needsDisplay = true
    }

    @objc public func copy(_ sender: Any?) {
        guard let runtime = runtime else { return }
        if let sel = quickEditSelection {
            copyQuickEditSelection(sel)
            quickEditSelection = nil
            needsDisplay = true
            return
        }
        let needed = f9_runtime_copy_active_text(runtime, nil, 0)
        guard needed > 0 else { return }
        var buf = [UInt8](repeating: 0, count: needed)
        let written = buf.withUnsafeMutableBufferPointer { ptr in
            f9_runtime_copy_active_text(runtime, ptr.baseAddress, needed)
        }
        if written > 0, let text = String(bytes: buf.prefix(written), encoding: .utf8), !text.isEmpty {
            _ = F9MacPlatform.setClipboardText(text)
        }
    }

    @objc public func paste(_ sender: Any?) {
        guard let runtime = runtime, let text = F9MacPlatform.getClipboardText(), !text.isEmpty else { return }
        let utf8 = Array(text.utf8)
        utf8.withUnsafeBufferPointer { ptr in
            _ = f9_runtime_paste_text(runtime, ptr.baseAddress, ptr.count)
        }
        needsDisplay = true
    }

    public func extractQuickEditText(_ sel: QuickEditSelection) -> String {
        guard let runtime = runtime else { return "" }
        let anchorCol = UInt16(clamping: sel.anchorCol)
        let anchorRow = UInt16(clamping: sel.anchorRow)
        let currentCol = UInt16(clamping: sel.currentCol)
        let currentRow = UInt16(clamping: sel.currentRow)
        let required = f9_runtime_screen_selection_copy(
            runtime, anchorCol, anchorRow, currentCol, currentRow, sel.blockMode, nil, 0
        )
        guard required > 0 else { return "" }
        var buf = [UInt8](repeating: 0, count: required)
        let written = buf.withUnsafeMutableBufferPointer { ptr in
            f9_runtime_screen_selection_copy(
                runtime, anchorCol, anchorRow, currentCol, currentRow, sel.blockMode,
                ptr.baseAddress, required
            )
        }
        return String(decoding: buf.prefix(written), as: UTF8.self)
    }

    // MARK: NSTextInputClient (macOS IME Composition)

    public func insertText(_ string: Any, replacementRange: NSRange) {
        guard let runtime = runtime else { return }
        let text: String
        if let s = string as? String {
            text = s
        } else if let attr = string as? NSAttributedString {
            text = attr.string
        } else {
            return
        }
        markedTextStorage = ""
        markedSelectedRange = NSRange(location: 0, length: 0)
        f9_runtime_set_ime_preedit(runtime, nil, 0)
        sendUtf8Text(text)
        handledByIME = true
        needsDisplay = true
    }

    public func setMarkedText(_ string: Any, selectedRange: NSRange, replacementRange: NSRange) {
        guard let runtime = runtime else { return }
        let text: String
        if let s = string as? String {
            text = s
        } else if let attr = string as? NSAttributedString {
            text = attr.string
        } else {
            text = ""
        }
        markedTextStorage = text
        markedSelectedRange = selectedRange
        let utf8 = Array(text.utf8)
        utf8.withUnsafeBufferPointer { ptr in
            f9_runtime_set_ime_preedit(runtime, ptr.baseAddress, ptr.count)
        }
        handledByIME = true
        needsDisplay = true
    }

    public func unmarkText() {
        markedTextStorage = ""
        markedSelectedRange = NSRange(location: 0, length: 0)
        guard let runtime = runtime else { return }
        f9_runtime_set_ime_preedit(runtime, nil, 0)
        needsDisplay = true
    }

    public func selectedRange() -> NSRange {
        NSRange(location: 0, length: 0)
    }

    public func markedRange() -> NSRange {
        markedTextStorage.isEmpty
            ? NSRange(location: NSNotFound, length: 0)
            : NSRange(location: 0, length: markedTextStorage.utf16.count)
    }

    public func hasMarkedText() -> Bool {
        !markedTextStorage.isEmpty
    }

    public func attributedSubstring(forProposedRange range: NSRange, actualRange: NSRangePointer?) -> NSAttributedString? {
        nil
    }

    public func validAttributesForMarkedText() -> [NSAttributedString.Key] {
        [.underlineStyle, .foregroundColor]
    }

    public func firstRect(forCharacterRange range: NSRange, actualRange: NSRangePointer?) -> NSRect {
        let local = NSRect(x: renderer.cellWidth * 4, y: renderer.cellHeight * 4, width: renderer.cellWidth, height: renderer.cellHeight)
        guard let win = window else { return local }
        let winRect = convert(local, to: nil)
        return win.convertToScreen(winRect)
    }

    public func characterIndex(for point: NSPoint) -> Int {
        0
    }

    public override func doCommand(by selector: Selector) {
        // Prevent NSBeep when interpretKeyEvents delegates non-text selectors.
        _ = selector
    }

    // MARK: Helpers

    private func sendUtf8Text(_ text: String) {
        guard let runtime = runtime else { return }
        let utf8 = Array(text.utf8)
        guard !utf8.isEmpty else { return }
        _ = utf8.withUnsafeBufferPointer { ptr in
            f9_runtime_send_text(runtime, ptr.baseAddress, ptr.count)
        }
    }

    private func cellPosition(for event: NSEvent) -> (col: Int, row: Int) {
        guard let runtime = runtime else { return (0, 0) }
        let pt = convert(event.locationInWindow, from: nil)
        let view = f9_runtime_grid_view(runtime)
        let maxCol = max(0, Int(view.cols) - 1)
        let maxRow = max(0, Int(view.rows) - 1)
        let col = min(max(0, Int(floor(pt.x / renderer.cellWidth))), maxCol)
        let row = min(max(0, Int(floor(pt.y / renderer.cellHeight))), maxRow)
        return (col, row)
    }

    private func encodeModifiers(_ flags: NSEvent.ModifierFlags) -> UInt8 {
        F9KeyTranslator.encodeModifiers(flags)
    }
}
