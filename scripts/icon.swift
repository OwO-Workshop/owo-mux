// Code Buddy's app icon (Option B — Terminal Buddy): a black Big Sur squircle, a dark-gray terminal chassis,
// a neutral-gray screen housing the UwU face, and a dead-centered >_ prompt on the chin, drawn from vectors at every size.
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

let black = CGColor(gray: 0, alpha: 1)                                    // #000000 squircle body & strokes
let screenGray = CGColor(srgbRed: 0.58, green: 0.58, blue: 0.58, alpha: 1) // #949494 primary neutral gray (matches 3kc)
let chassisGray = CGColor(srgbRed: 0.37, green: 0.37, blue: 0.37, alpha: 1) // #5E5E5E chassis & trim gray (matches 3kc)

let gridSize: CGFloat = 1024
let squircleHalf: CGFloat = 412
let squircleExponent: CGFloat = 5
let dmgWidth: CGFloat = 640
let dmgHeight: CGFloat = 400

// Big Sur's icon body (824 of 1024, centered) as an n=5 superellipse for continuous corners.
func squircle(_ half: CGFloat, n: CGFloat = squircleExponent) -> CGPath {
    let path = CGMutablePath()
    for degree in 0..<360 {
        let theta = CGFloat(degree) * .pi / 180
        let cosTheta = cos(theta)
        let sinTheta = sin(theta)
        let point = CGPoint(
            x: half * copysign(pow(abs(cosTheta), 2 / n), cosTheta),
            y: half * copysign(pow(abs(sinTheta), 2 / n), sinTheta)
        )
        if degree == 0 {
            path.move(to: point)
        } else {
            path.addLine(to: point)
        }
    }
    path.closeSubpath()
    return path
}

func uwuFacePath(
    y: CGFloat,
    eyeX: CGFloat,
    eyeHalf: CGFloat,
    eyeTop: CGFloat,
    eyeBowl: CGFloat,
    mouthX: CGFloat,
    mouth: CGFloat,
    mouthY: CGFloat
) -> CGPath {
    let path = CGMutablePath()
    for side: CGFloat in [-1, 1] {
        let centerX = side * eyeX
        path.move(to: CGPoint(x: centerX - eyeHalf, y: y + eyeTop))
        path.addArc(
            center: CGPoint(x: centerX, y: y + eyeBowl),
            radius: eyeHalf,
            startAngle: .pi,
            endAngle: 0,
            clockwise: false
        )
        path.addLine(to: CGPoint(x: centerX + eyeHalf, y: y + eyeTop))
    }
    guard mouth > 0 else { return path }
    let crossAngle = acos(min(mouthX / mouth, 1))
    let my = y + mouthY
    path.move(to: CGPoint(x: -mouthX - mouth, y: my))
    path.addArc(center: CGPoint(x: -mouthX, y: my), radius: mouth, startAngle: .pi, endAngle: -crossAngle, clockwise: false)
    path.addArc(center: CGPoint(x: mouthX, y: my), radius: mouth, startAngle: .pi + crossAngle, endAngle: 0, clockwise: false)
    return path
}

func drawPromptGlyph(
    _ ctx: CGContext,
    originX: CGFloat,
    centerY: CGFloat,
    chevronWidth: CGFloat,
    chevronHeight: CGFloat,
    dashGap: CGFloat,
    dashWidth: CGFloat,
    lineWidth: CGFloat
) {
    let path = CGMutablePath()
    path.move(to: CGPoint(x: originX, y: centerY + chevronHeight))
    path.addLine(to: CGPoint(x: originX + chevronWidth, y: centerY))
    path.addLine(to: CGPoint(x: originX, y: centerY - chevronHeight))
    let dashStartX = originX + chevronWidth + dashGap
    let dashY = centerY - chevronHeight
    path.move(to: CGPoint(x: dashStartX, y: dashY))
    path.addLine(to: CGPoint(x: dashStartX + dashWidth, y: dashY))
    ctx.addPath(path)
    ctx.setStrokeColor(black)
    ctx.setLineWidth(lineWidth)
    ctx.setLineCap(.round)
    ctx.setLineJoin(.round)
    ctx.strokePath()
}

// Below 64px curved w arcs blur, so lay down the six crisp square pixels: X.XX.X over .X..X.
func drawPixelMouth(_ ctx: CGContext, y: CGFloat, mouthY: CGFloat, pixel: CGFloat) {
    ctx.setFillColor(black)
    let coords: [(CGFloat, CGFloat)] = [(-3, 0), (-1, 0), (0, 0), (2, 0), (-2, -1), (1, -1)]
    for (x, dy) in coords {
        ctx.fill(CGRect(x: x * pixel, y: y + mouthY + (dy - 0.5) * pixel, width: pixel, height: pixel))
    }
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

// Renders one s x s pixel icon straight from vectors so 32px and 16px get pixel-crisp layouts.
func renderIcon(_ size: Int) throws -> Data {
    let ctx = try makeContext(width: size, height: size)
    let scale = CGFloat(size) / gridSize
    ctx.scaleBy(x: scale, y: scale)
    ctx.translateBy(x: gridSize / 2, y: gridSize / 2)

    ctx.saveGState()
    if size > 32 {
        ctx.setShadow(
            offset: CGSize(width: 0, height: -10 * scale),
            blur: 20 * scale,
            color: CGColor(gray: 0, alpha: 0.3)
        )
    }
    let bodyHalf = size > 32 ? squircleHalf : (squircleHalf * scale).rounded(.up) / scale
    ctx.addPath(squircle(bodyHalf))
    ctx.setFillColor(black)
    ctx.fillPath()
    ctx.restoreGState()

    if size <= 16 {
        let screenRect = CGRect(x: -320, y: -288, width: 640, height: 576)
        ctx.setFillColor(screenGray)
        ctx.addPath(CGPath(roundedRect: screenRect, cornerWidth: 128, cornerHeight: 128, transform: nil))
        ctx.fillPath()

        let face = uwuFacePath(y: 0, eyeX: 160, eyeHalf: 64, eyeTop: 128, eyeBowl: 64, mouthX: 0, mouth: 0, mouthY: -96)
        ctx.addPath(face)
        ctx.setStrokeColor(black)
        ctx.setLineWidth(64)
        ctx.setLineCap(.round)
        ctx.setLineJoin(.round)
        ctx.strokePath()
        drawPixelMouth(ctx, y: 0, mouthY: -96, pixel: 64)
    } else if size <= 32 {
        let px: CGFloat = 32
        let outer = CGRect(x: -10 * px, y: -9 * px, width: 20 * px, height: 18 * px)
        ctx.setFillColor(chassisGray)
        ctx.addPath(CGPath(roundedRect: outer, cornerWidth: 3 * px, cornerHeight: 3 * px, transform: nil))
        ctx.fillPath()

        let screen = CGRect(
            x: outer.minX + px,
            y: outer.minY + 2 * px,
            width: outer.width - 2 * px,
            height: outer.height - 3 * px
        )
        ctx.setFillColor(screenGray)
        ctx.addPath(CGPath(roundedRect: screen, cornerWidth: 2 * px, cornerHeight: 2 * px, transform: nil))
        ctx.fillPath()

        let face = uwuFacePath(
            y: 1.5 * px,
            eyeX: 4 * px,
            eyeHalf: 1.5 * px,
            eyeTop: 2 * px,
            eyeBowl: 0.5 * px,
            mouthX: 0,
            mouth: 0,
            mouthY: -3 * px
        )
        ctx.addPath(face)
        ctx.setStrokeColor(black)
        ctx.setLineWidth(px)
        ctx.setLineCap(.round)
        ctx.setLineJoin(.round)
        ctx.strokePath()
        drawPixelMouth(ctx, y: 1.5 * px, mouthY: -3 * px, pixel: px)
    } else {
        let chassis = CGRect(x: -280, y: -248, width: 560, height: 504)
        ctx.setFillColor(chassisGray)
        ctx.addPath(CGPath(roundedRect: chassis, cornerWidth: 96, cornerHeight: 96, transform: nil))
        ctx.fillPath()

        let screen = CGRect(x: -248, y: -152, width: 496, height: 376)
        ctx.setFillColor(screenGray)
        ctx.addPath(CGPath(roundedRect: screen, cornerWidth: 68, cornerHeight: 68, transform: nil))
        ctx.fillPath()

        let face = uwuFacePath(y: 36, eyeX: 100, eyeHalf: 34, eyeTop: 42, eyeBowl: 12, mouthX: 22, mouth: 24, mouthY: -44)
        ctx.addPath(face)
        ctx.setStrokeColor(black)
        ctx.setLineWidth(26)
        ctx.setLineCap(.round)
        ctx.setLineJoin(.round)
        ctx.strokePath()

        drawPromptGlyph(
            ctx,
            originX: -45,
            centerY: -200,
            chevronWidth: 24,
            chevronHeight: 16,
            dashGap: 18,
            dashWidth: 48,
            lineWidth: 16
        )
    }

    return try encodePNG(ctx)
}

// 640x400 pt Retina DMG background (y-down matching Finder): Code Buddy.app at (160, 185), Applications at (480, 185).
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
    ctx.move(to: from)
    ctx.addQuadCurve(to: to, control: control)
    let landingAngle = atan2(to.y - control.y, to.x - control.x)
    for turn: CGFloat in [-0.6, 0.6] {
        ctx.move(to: to)
        ctx.addLine(to: CGPoint(x: to.x - 11 * cos(landingAngle + turn), y: to.y - 11 * sin(landingAngle + turn)))
    }
    ctx.setStrokeColor(chassisGray)
    ctx.setLineWidth(2.5)
    ctx.setLineCap(.round)
    ctx.setLineJoin(.round)
    ctx.strokePath()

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
    try drawCentered("drag Code Buddy into Applications - then open it from there", y: 300, pt: 15, weight: .medium, color: screenGray)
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
    var index = 1
    while index < argv.count {
        let arg = argv[index]
        switch arg {
        case "--signed":
            opts.signed = true
        case "--ad-hoc":
            opts.signed = false
        case "--logo":
            guard index + 1 < argv.count else {
                throw IconError.invalidArguments("missing value for --logo")
            }
            index += 1
            opts.logoPath = argv[index]
        case "-h", "--help":
            print("usage: swift scripts/icon.swift [--signed | --ad-hoc] [--logo <logo.png>] <out-dir> [logo.png]")
            exit(0)
        default:
            if arg.hasPrefix("-") {
                throw IconError.invalidArguments("unknown option: \(arg)")
            }
            positionals.append(arg)
        }
        index += 1
    }
    guard positionals.count >= 1 && positionals.count <= 2 else {
        throw IconError.invalidArguments("usage: swift scripts/icon.swift [--signed | --ad-hoc] <out-dir> [logo.png]")
    }
    opts.outDir = positionals[0]
    if positionals.count == 2 {
        if opts.logoPath != nil {
            throw IconError.invalidArguments("logo path specified both via --logo and positional argument")
        }
        opts.logoPath = positionals[1]
    }
    return opts
}

do {
    let options = try parseArgs(CommandLine.arguments)
    let outURL = URL(fileURLWithPath: options.outDir)
    let iconsetURL = outURL.appendingPathComponent("AppIcon.iconset")
    try FileManager.default.createDirectory(at: iconsetURL, withIntermediateDirectories: true)

    for pt in [16, 32, 128, 256, 512] {
        try renderIcon(pt).write(to: iconsetURL.appendingPathComponent("icon_\(pt)x\(pt).png"))
        try renderIcon(pt * 2).write(to: iconsetURL.appendingPathComponent("icon_\(pt)x\(pt)@2x.png"))
    }

    if let logoPath = options.logoPath {
        let logoURL = URL(fileURLWithPath: logoPath)
        try FileManager.default.createDirectory(at: logoURL.deletingLastPathComponent(), withIntermediateDirectories: true)
        try renderIcon(512).write(to: logoURL)
    }

    try renderBackground(scale: 1, signed: options.signed).write(to: outURL.appendingPathComponent("background.png"))
    try renderBackground(scale: 2, signed: options.signed).write(to: outURL.appendingPathComponent("background@2x.png"))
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
