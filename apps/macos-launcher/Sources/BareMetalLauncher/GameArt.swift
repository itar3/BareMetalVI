import AppKit
import Foundation

/// The home screen's art and title, read at run time from the tester's own game folder: the
/// title's package config names its splash image, square logos and display name. Nothing of it is
/// copied anywhere; the repository holds none of it.
struct GameArt: Equatable {
    var background: NSImage?
    var logo: NSImage?
    var displayName: String?
    var backgroundColor: NSColor?

    static let empty = GameArt()

    /// Reads `MicrosoftGame.config` (any case) for its ShellVisuals entry. Runs off the main
    /// thread: a game folder in Downloads waits on macOS's permission prompt the first time.
    static func load(gameFolder: URL?, fallbackImage: URL?) async -> GameArt {
        await Task.detached(priority: .userInitiated) {
            var art = GameArt()
            if let gameFolder, let visuals = shellVisuals(in: gameFolder) {
                art.displayName = visuals["DefaultDisplayName"]
                if let file = visuals["SplashScreenImage"] { art.background = image(gameFolder, file) }
                for key in ["Square480x480Logo", "Square150x150Logo", "StoreLogo"] where art.logo == nil {
                    if let file = visuals[key] { art.logo = image(gameFolder, file) }
                }
                art.backgroundColor = visuals["BackgroundColor"].flatMap(color)
            }
            if art.background == nil, let fallbackImage { art.background = NSImage(contentsOf: fallbackImage) }
            return art
        }.value
    }

    private static func shellVisuals(in folder: URL) -> [String: String]? {
        guard let names = try? FileManager.default.contentsOfDirectory(atPath: folder.path),
              let name = names.first(where: { $0.lowercased() == "microsoftgame.config" }),
              let text = try? String(contentsOf: folder.appendingPathComponent(name), encoding: .utf8),
              let start = text.range(of: "<ShellVisuals", options: .caseInsensitive),
              let end = text[start.upperBound...].range(of: ">") else { return nil }
        let element = String(text[start.upperBound..<end.lowerBound])
        var attributes: [String: String] = [:]
        let pattern = try? NSRegularExpression(pattern: "([A-Za-z0-9]+)\\s*=\\s*\"([^\"]*)\"")
        for match in pattern?.matches(in: element, range: NSRange(element.startIndex..., in: element)) ?? [] {
            guard let key = Range(match.range(at: 1), in: element), let value = Range(match.range(at: 2), in: element) else { continue }
            attributes[String(element[key])] = String(element[value])
        }
        return attributes
    }

    /// An image the config names, only from inside the game folder.
    private static func image(_ folder: URL, _ relative: String) -> NSImage? {
        let url = folder.appendingPathComponent(relative.replacingOccurrences(of: "\\", with: "/")).standardizedFileURL
        guard url.path.hasPrefix(folder.standardizedFileURL.path + "/") else { return nil }
        return NSImage(contentsOf: url)
    }

    private static func color(_ hex: String) -> NSColor? {
        let digits = hex.trimmingCharacters(in: CharacterSet(charactersIn: "#"))
        guard digits.count == 6, let value = Int(digits, radix: 16) else { return nil }
        return NSColor(srgbRed: CGFloat((value >> 16) & 0xFF) / 255, green: CGFloat((value >> 8) & 0xFF) / 255,
                       blue: CGFloat(value & 0xFF) / 255, alpha: 1)
    }
}
