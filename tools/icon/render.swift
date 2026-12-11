// Renders Mezkaa's app icon (1024x1024 PNG with the macOS margin) from the Arabic letter meem (م)
// in the Diwan Thuluth font that ships with macOS: the sun sits at the centre of the letter's curve and the
// moon rides its tail, its orbit, because Mezkaa works day and night.
// Run on macOS: swift tools/icon/render.swift src-tauri/icons/source.png && npx tauri icon src-tauri/icons/source.png
import Foundation
import CoreText
import CoreGraphics
import ImageIO
import UniformTypeIdentifiers

// Positions are fractions of the letter's box (x from the left, y from the top); sizes are fractions of its width.
let sun = (x: CGFloat(0.145), y: CGFloat(0.71), r: CGFloat(0.062))   // at the centre of the curve
let moon = (x: CGFloat(0.09), y: CGFloat(0.49), r: CGFloat(0.044))   // on the tail, its orbit
let weight: CGFloat = 12        // extra stroke width so the letter holds at small sizes
let sunlitOrbit = true          // the orbit nearest the sun warms to gold
guard CommandLine.arguments.count == 2 else { print("usage: swift tools/icon/render.swift <out.png>"); exit(2) }
let out = CommandLine.arguments[1]

let url = URL(fileURLWithPath: "/System/Library/Fonts/Supplemental/Diwan Thuluth.ttf")
let descs = CTFontManagerCreateFontDescriptorsFromURL(url as CFURL) as! [CTFontDescriptor]
let font = CTFontCreateWithFontDescriptor(descs[0], 600, nil)
let line = CTLineCreateWithAttributedString(NSAttributedString(string: "م", attributes: [kCTFontAttributeName as NSAttributedString.Key: font]))
let glyph = CGMutablePath()
for run in CTLineGetGlyphRuns(line) as! [CTRun] {
  let n = CTRunGetGlyphCount(run)
  var g = [CGGlyph](repeating: 0, count: n); var p = [CGPoint](repeating: .zero, count: n)
  CTRunGetGlyphs(run, CFRange(location: 0, length: n), &g); CTRunGetPositions(run, CFRange(location: 0, length: n), &p)
  let rf = (CTRunGetAttributes(run) as NSDictionary)[kCTFontAttributeName] as! CTFont
  for i in 0..<n { if let q = CTFontCreatePathForGlyph(rf, g[i], nil) { glyph.addPath(q, transform: CGAffineTransform(translationX: p[i].x, y: p[i].y)) } }
}
let b = glyph.boundingBoxOfPath
let S: CGFloat = 1024
let cs = CGColorSpaceCreateDeviceRGB()
func c(_ h: UInt32, _ al: CGFloat = 1) -> CGColor { CGColor(red: CGFloat((h>>16)&255)/255, green: CGFloat((h>>8)&255)/255, blue: CGFloat(h&255)/255, alpha: al) }
func grad(_ cols: [CGColor], _ locs: [CGFloat]) -> CGGradient { CGGradient(colorsSpace: cs, colors: cols as CFArray, locations: locs)! }

let ctx = CGContext(data: nil, width: Int(S), height: Int(S), bitsPerComponent: 8, bytesPerRow: 0, space: cs, bitmapInfo: CGImageAlphaInfo.premultipliedLast.rawValue)!
// tile (macOS grid: 824 square at 100, radius ~185), drop shadow
let tileR = CGRect(x: 100, y: 100, width: 824, height: 824)
let tile = CGPath(roundedRect: tileR, cornerWidth: 185, cornerHeight: 185, transform: nil)
ctx.saveGState(); ctx.setShadow(offset: CGSize(width: 0, height: -12), blur: 30, color: c(0x000000, 0.45))
ctx.addPath(tile); ctx.setFillColor(c(0x15181d)); ctx.fillPath(); ctx.restoreGState()
ctx.saveGState(); ctx.addPath(tile); ctx.clip()
ctx.drawLinearGradient(grad([c(0x2b303a), c(0x16191f), c(0x0c0e12)], [0, 0.55, 1]), start: CGPoint(x: 0, y: 924), end: CGPoint(x: 0, y: 100), options: [])
// soft blue ambient glow behind the letter
ctx.drawRadialGradient(grad([c(0x3b6cf6, 0.28), c(0x3b6cf6, 0)], [0, 1]), startCenter: CGPoint(x: 560, y: 520), startRadius: 0, endCenter: CGPoint(x: 560, y: 520), endRadius: 420, options: [])
ctx.restoreGState()
// tile rim
ctx.saveGState(); ctx.addPath(tile); ctx.setStrokeColor(c(0xffffff, 0.10)); ctx.setLineWidth(3); ctx.strokePath(); ctx.restoreGState()

// place glyph: width 640, centered
let gw: CGFloat = 640, sc = gw / b.width, gh = b.height * sc
let ox = (S - gw)/2, oy = (S - gh)/2 + 10
var t = CGAffineTransform(translationX: ox, y: oy).scaledBy(x: sc, y: sc).translatedBy(x: -b.minX, y: -b.minY)
let thin = glyph.copy(using: &t)!
let meem = thin.union(thin.copy(strokingWithWidth: weight, lineCap: .round, lineJoin: .round, miterLimit: 1))

func at(_ fx: CGFloat, _ fy: CGFloat) -> CGPoint { CGPoint(x: ox + fx*gw, y: oy + gh - fy*gh) }
let sc0 = at(sun.x, sun.y), sr = sun.r*gw
let mc = at(moon.x, moon.y), mr = moon.r*gw
func disc(_ p: CGPoint, _ r: CGFloat) -> CGRect { CGRect(x: p.x-r, y: p.y-r, width: 2*r, height: 2*r) }

// letter glow + glass body
ctx.saveGState(); ctx.setShadow(offset: .zero, blur: 60, color: c(0x3b6cf6, 0.85))
ctx.addPath(meem); ctx.setFillColor(c(0x3b6cf6)); ctx.fillPath(); ctx.restoreGState()
ctx.saveGState(); ctx.addPath(meem); ctx.clip()
ctx.drawLinearGradient(grad([c(0xb9d6ff), c(0x5b8cff), c(0x2f4fe6), c(0x2a1fa8)], [0, 0.35, 0.7, 1]), start: CGPoint(x: ox+gw, y: oy+gh), end: CGPoint(x: ox, y: oy), options: [])
// sunlight on the orbit: the stroke nearest the sun warms
if sunlitOrbit { ctx.drawRadialGradient(grad([c(0xffc24a, 0.85), c(0xffa040, 0.45), c(0xffa040, 0)], [0, 0.45, 1]), startCenter: sc0, startRadius: 0, endCenter: sc0, endRadius: sr*3.6, options: []) }
ctx.restoreGState()
ctx.saveGState(); ctx.addPath(meem); ctx.clip(); ctx.addPath(meem); ctx.setStrokeColor(c(0xe6f0ff, 0.55)); ctx.setLineWidth(5); ctx.strokePath(); ctx.restoreGState()
ctx.saveGState(); ctx.addPath(meem); ctx.clip(); ctx.setBlendMode(.screen)
ctx.drawLinearGradient(grad([c(0xffffff, 0.45), c(0xffffff, 0.0)], [0, 1]), start: CGPoint(x: 0, y: oy+gh), end: CGPoint(x: 0, y: oy+gh*0.45), options: [])
ctx.restoreGState()

// SUN at the centre of the curve: corona, body, gloss
ctx.saveGState()
ctx.drawRadialGradient(grad([c(0xffb547, 0.55), c(0xff8a2a, 0.18), c(0xff8a2a, 0)], [0, 0.45, 1]), startCenter: sc0, startRadius: sr*0.9, endCenter: sc0, endRadius: sr*2.6, options: [])
ctx.setShadow(offset: .zero, blur: sr*0.9, color: c(0xffb547, 1))
ctx.addEllipse(in: disc(sc0, sr)); ctx.setFillColor(c(0xffb547)); ctx.fillPath(); ctx.restoreGState()
ctx.saveGState(); ctx.addEllipse(in: disc(sc0, sr)); ctx.clip()
ctx.drawRadialGradient(grad([c(0xfffbe0), c(0xffd35a), c(0xf28a1c)], [0, 0.45, 1]), startCenter: CGPoint(x: sc0.x-sr*0.3, y: sc0.y+sr*0.3), startRadius: 0, endCenter: sc0, endRadius: sr, options: [.drawsAfterEndLocation])
ctx.restoreGState()

// MOON on the orbit: dark ring gap, glow, body, craters, terminator shadow facing away from the sun
let g = mr*1.3
ctx.addEllipse(in: disc(mc, g)); ctx.setFillColor(c(0x191c23)); ctx.fillPath()
ctx.saveGState(); ctx.setShadow(offset: .zero, blur: mr*0.8, color: c(0xcfe0ff, 0.6))
ctx.addEllipse(in: disc(mc, mr)); ctx.setFillColor(c(0xc9d3ea)); ctx.fillPath(); ctx.restoreGState()
ctx.saveGState(); ctx.addEllipse(in: disc(mc, mr)); ctx.clip()
// lit side faces the sun
let dx = sc0.x - mc.x, dy = sc0.y - mc.y, dl = max(1, (dx*dx+dy*dy).squareRoot())
let ux = dx/dl, uy = dy/dl
ctx.drawRadialGradient(grad([c(0xf4f7ff), c(0xb9c4de), c(0x7d89a8)], [0, 0.55, 1]), startCenter: CGPoint(x: mc.x+ux*mr*0.45, y: mc.y+uy*mr*0.45), startRadius: 0, endCenter: mc, endRadius: mr*1.05, options: [.drawsAfterEndLocation])
for (cx, cy, rr) in [(0.35, 0.3, 0.16), (-0.3, -0.25, 0.12), (0.05, -0.45, 0.09), (-0.4, 0.35, 0.08)] as [(CGFloat, CGFloat, CGFloat)] {
  ctx.addEllipse(in: disc(CGPoint(x: mc.x+cx*mr, y: mc.y+cy*mr), rr*mr)); ctx.setFillColor(c(0x6f7b99, 0.45)); ctx.fillPath() }
// night side: shadow on the half away from the sun
ctx.drawLinearGradient(grad([c(0x0b0e1a, 0), c(0x0b0e1a, 0.75)], [0.45, 1]), start: CGPoint(x: mc.x+ux*mr, y: mc.y+uy*mr), end: CGPoint(x: mc.x-ux*mr, y: mc.y-uy*mr), options: [.drawsAfterEndLocation])
ctx.restoreGState()

let img = ctx.makeImage()!
let d = CGImageDestinationCreateWithURL(URL(fileURLWithPath: out) as CFURL, UTType.png.identifier as CFString, 1, nil)!
CGImageDestinationAddImage(d, img, nil); CGImageDestinationFinalize(d)
