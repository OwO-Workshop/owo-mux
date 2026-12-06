// Generates OwO Mux's AppIcon.iconset, 512x512 docs/logo.png, and Retina DMG backgrounds
// from the canonical Figma product icon at .owo-spec/assets/product-icons/png/owo-mux.png.
// usage: swift scripts/icon.swift [--signed | --ad-hoc] <out-dir> [logo.png]
import AppKit

enum IconError: Error, CustomStringConvertible {
    case invalidArguments(String)
    case graphicsInit(String)

    var description: String {
        switch self {
        case .invalidArguments(let message): return message
        case .graphicsInit(let message): return message
        }
    }
}

let usageMessage = "usage: swift scripts/icon.swift [--signed | --ad-hoc] <out-dir> [logo.png]"

let black = CGColor(gray: 0, alpha: 1)
let screenGray = CGColor(srgbRed: 0.58, green: 0.58, blue: 0.58, alpha: 1)
let chassisGray = CGColor(srgbRed: 0.37, green: 0.37, blue: 0.37, alpha: 1)

let logoSize = 512
let iconsetPointSizes = [16, 32, 128, 256, 512]
let dmgWidth: CGFloat = 640
let dmgHeight: CGFloat = 400

let canonicalIconRelativePath = ".owo-spec/assets/product-icons/png/owo-mux.png"

func strokeRounded(_ ctx: CGContext, path: CGPath, color: CGColor, lineWidth: CGFloat) {
    ctx.addPath(path)
    ctx.setStrokeColor(color)
    ctx.setLineWidth(lineWidth)
    ctx.setLineCap(.round)
    ctx.setLineJoin(.round)
    ctx.strokePath()
}

func makeContext(width: Int, height: Int) throws -> CGContext {
    guard let space = CGColorSpace(name: CGColorSpace.sRGB) else {
        throw IconError.graphicsInit("failed to create sRGB CGColorSpace")
    }
    guard let ctx = CGContext(
        data: nil,
        width: width,
        height: height,
        bitsPerComponent: 8,
        bytesPerRow: 0,
        space: space,
        bitmapInfo: CGImageAlphaInfo.premultipliedLast.rawValue
    ) else {
        throw IconError.graphicsInit("failed to create \(width)x\(height) CGContext")
    }
    return ctx
}

func encodePNG(_ ctx: CGContext, pointSize: NSSize? = nil) throws -> Data {
    guard let image = ctx.makeImage() else {
        throw IconError.graphicsInit("failed to snapshot CGImage from context")
    }
    let rep = NSBitmapImageRep(cgImage: image)
    if let size = pointSize {
        rep.size = size
    }
    guard let data = rep.representation(using: .png, properties: [:]) else {
        throw IconError.graphicsInit("failed to encode PNG data")
    }
    return data
}

func loadCanonicalIcon() throws -> (data: Data, image: CGImage) {
    let repoRoot = URL(fileURLWithPath: #filePath)
        .standardizedFileURL
        .deletingLastPathComponent()
        .deletingLastPathComponent()
    let iconURL = repoRoot.appendingPathComponent(canonicalIconRelativePath)
    let data: Data
    do {
        data = try Data(contentsOf: iconURL)
    } catch {
        throw IconError.graphicsInit("failed to read canonical icon at \(iconURL.path): \(error)")
    }
    guard let rep = NSBitmapImageRep(data: data), let image = rep.cgImage else {
        throw IconError.graphicsInit("failed to decode PNG at \(iconURL.path)")
    }
    return (data, image)
}

func renderIcon(_ size: Int, sourceData: Data, sourceImage: CGImage) throws -> Data {
    if size == sourceImage.width && size == sourceImage.height {
        return sourceData
    }
    let ctx = try makeContext(width: size, height: size)
    ctx.interpolationQuality = .high
    ctx.draw(sourceImage, in: CGRect(x: 0, y: 0, width: size, height: size))
    return try encodePNG(ctx)
}

// 640x400 pt Retina DMG background (y-down matching Finder): OwO Mux.app at (160, 185), Applications at (480, 185).
func renderBackground(scale: CGFloat, signed: Bool) throws -> Data {
    let pixelWidth = Int(dmgWidth * scale)
    let pixelHeight = Int(dmgHeight * scale)
    let ctx = try makeContext(width: pixelWidth, height: pixelHeight)

    ctx.setFillColor(black)
    ctx.fill(CGRect(x: 0, y: 0, width: CGFloat(pixelWidth), height: CGFloat(pixelHeight)))
    ctx.translateBy(x: 0, y: CGFloat(pixelHeight))
    ctx.scaleBy(x: scale, y: -scale)

    let from = CGPoint(x: 238, y: 182)
    let to = CGPoint(x: 402, y: 182)
    let control = CGPoint(x: 320, y: 142)
    let arrow = CGMutablePath()
    arrow.move(to: from)
    arrow.addQuadCurve(to: to, control: control)
    let landingAngle = atan2(to.y - control.y, to.x - control.x)
    for turn: CGFloat in [-0.6, 0.6] {
        arrow.move(to: to)
        arrow.addLine(to: CGPoint(x: to.x - 11 * cos(landingAngle + turn), y: to.y - 11 * sin(landingAngle + turn)))
    }
    strokeRounded(ctx, path: arrow, color: chassisGray, lineWidth: 2.5)

    NSGraphicsContext.saveGraphicsState()
    defer { NSGraphicsContext.restoreGraphicsState() }
    NSGraphicsContext.current = NSGraphicsContext(cgContext: ctx, flipped: true)

    func drawCentered(_ text: String, y: CGFloat, pt: CGFloat, weight: NSFont.Weight, color: CGColor) throws {
        guard let nsColor = NSColor(cgColor: color) else {
            throw IconError.graphicsInit("failed to convert CGColor to NSColor")
        }
        let plain = NSFont.systemFont(ofSize: pt, weight: weight)
        let font = NSFont(descriptor: plain.fontDescriptor.withDesign(.rounded) ?? plain.fontDescriptor, size: pt) ?? plain
        let line = NSAttributedString(string: text, attributes: [.font: font, .foregroundColor: nsColor])
        line.draw(at: CGPoint(x: dmgWidth / 2 - line.size().width / 2, y: y))
    }

    try drawCentered("spawn. focus. ship.", y: 44, pt: 13, weight: .semibold, color: chassisGray)
    try drawCentered("drag OwO Mux into Applications - then open it from there", y: 300, pt: 15, weight: .medium, color: screenGray)
    if !signed {
        try drawCentered(
            "blocked the first time? System Settings > Privacy & Security > Open Anyway",
            y: 330,
            pt: 11,
            weight: .regular,
            color: chassisGray
        )
    }

    return try encodePNG(ctx, pointSize: NSSize(width: dmgWidth, height: dmgHeight))
}

struct Options {
    var signed: Bool = false
    var outDir: String = ""
    var logoPath: String? = nil
}

func parseArgs(_ argv: [String]) throws -> Options {
    var opts = Options()
    var positionals: [String] = []
    for arg in argv.dropFirst() {
        switch arg {
        case "--signed":
            opts.signed = true
        case "--ad-hoc":
            opts.signed = false
        case "-h", "--help":
            print(usageMessage)
            exit(0)
        default:
            if arg.hasPrefix("-") {
                throw IconError.invalidArguments("unknown option: \(arg)")
            }
            positionals.append(arg)
        }
    }
    guard positionals.count >= 1 && positionals.count <= 2 else {
        throw IconError.invalidArguments(usageMessage)
    }
    guard !positionals[0].isEmpty else {
        throw IconError.invalidArguments("out-dir must not be empty")
    }
    opts.outDir = positionals[0]
    if positionals.count == 2 {
        guard !positionals[1].isEmpty else {
            throw IconError.invalidArguments("logo.png path must not be empty")
        }
        opts.logoPath = positionals[1]
    }
    return opts
}

do {
    let options = try parseArgs(CommandLine.arguments)
    let canonical = try loadCanonicalIcon()
    let outURL = URL(fileURLWithPath: options.outDir)
    let iconsetURL = outURL.appendingPathComponent("AppIcon.iconset")
    try FileManager.default.createDirectory(at: iconsetURL, withIntermediateDirectories: true)

    for pt in iconsetPointSizes {
        try renderIcon(pt, sourceData: canonical.data, sourceImage: canonical.image)
            .write(to: iconsetURL.appendingPathComponent("icon_\(pt)x\(pt).png"), options: .atomic)
        try renderIcon(pt * 2, sourceData: canonical.data, sourceImage: canonical.image)
            .write(to: iconsetURL.appendingPathComponent("icon_\(pt)x\(pt)@2x.png"), options: .atomic)
    }

    if let logoPath = options.logoPath {
        let logoURL = URL(fileURLWithPath: logoPath)
        try FileManager.default.createDirectory(at: logoURL.deletingLastPathComponent(), withIntermediateDirectories: true)
        try renderIcon(logoSize, sourceData: canonical.data, sourceImage: canonical.image)
            .write(to: logoURL, options: .atomic)
    }

    try renderBackground(scale: 1, signed: options.signed)
        .write(to: outURL.appendingPathComponent("background.png"), options: .atomic)
    try renderBackground(scale: 2, signed: options.signed)
        .write(to: outURL.appendingPathComponent("background@2x.png"), options: .atomic)
    print("wrote \(iconsetURL.path)")
} catch let err as IconError {
    FileHandle.standardError.write(Data("error: \(err.description)\n".utf8))
    switch err {
    case .invalidArguments: exit(2)
    case .graphicsInit: exit(1)
    }
} catch {
    FileHandle.standardError.write(Data("error: \(error)\n".utf8))
    exit(1)
}
