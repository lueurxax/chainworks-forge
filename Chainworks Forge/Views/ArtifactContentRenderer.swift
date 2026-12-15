import SwiftUI
import Foundation
import AppKit
import SwiftData

nonisolated enum ArtifactRenderProvenance: Equatable { case artifactBacked, explicit }

nonisolated struct ArtifactRenderContext: Equatable {
    let format: ArtifactFormat
    let artifactName: String?
    let localRoots: [URL]
    let provenance: ArtifactRenderProvenance

    static func explicit(format: ArtifactFormat, localRoots: [URL] = []) -> ArtifactRenderContext {
        explicitNamed(format: format, artifactName: nil, localRoots: localRoots)
    }

    static func explicitNamed(format: ArtifactFormat, artifactName: String?, localRoots: [URL] = []) -> ArtifactRenderContext {
        ArtifactRenderContext(format: format, artifactName: artifactName, localRoots: deduplicatedRoots(localRoots), provenance: .explicit)
    }

    private static func deduplicatedRoots(_ roots: [URL]) -> [URL] {
        var seen: Set<String> = []
        return roots.compactMap {
            let s = $0.standardizedFileURL
            return !s.path.isEmpty && seen.insert(s.path).inserted ? s : nil
        }
    }
}

nonisolated enum MarkdownImageSourcePolicy {
    case v1

    private static let allowedRenderableExtensions: Set<String> = [
        "png", "jpg", "jpeg", "gif", "webp", "bmp", "tif", "tiff", "heic", "heif", "pdf"
    ]
    private static let blockedAncestorExtensions: Set<String> = [
        "photoslibrary", "photolibrary", "app", "appex", "bundle", "framework",
        "plugin", "pkg", "xcodeproj", "xcworkspace", "playground"
    ]

    func resolve(source: String, localRoots: [URL]) -> URL? {
        let trimmed = source.trimmingCharacters(in: .whitespacesAndNewlines)
        guard !trimmed.isEmpty, !trimmed.split(separator: "/").contains("..") else { return nil }
        if let url = URL(string: trimmed), let scheme = url.scheme?.lowercased(), !scheme.isEmpty {
            return scheme == "file" && url.isFileURL ? resolveLocalURL(url, localRoots: localRoots) : nil
        }
        if trimmed.hasPrefix("/") { return resolveLocalURL(URL(fileURLWithPath: trimmed), localRoots: localRoots) }
        for root in localRoots {
            if let safe = resolveLocalURL(root.appendingPathComponent(trimmed).standardizedFileURL, localRoots: localRoots) { return safe }
        }
        return nil
    }

    private func resolveLocalURL(_ url: URL, localRoots: [URL]) -> URL? {
        let standardized = url.standardizedFileURL
        guard isPath(standardized.path, within: localRoots.map { $0.standardizedFileURL.path }) else { return nil }
        let resolvedPath = standardized.resolvingSymlinksInPath().path
        guard isPath(resolvedPath, within: localRoots.map { $0.resolvingSymlinksInPath().path }) else { return nil }
        return isSafeRenderableLocalFile(standardized) ? standardized : nil
    }

    private func isPath(_ path: String, within rootPaths: [String]) -> Bool {
        rootPaths.contains { path == $0 || path.hasPrefix($0 + "/") }
    }

    private func isSafeRenderableLocalFile(_ url: URL) -> Bool {
        let standardized = url.standardizedFileURL
        guard !standardized.path.isEmpty,
              Self.allowedRenderableExtensions.contains(standardized.pathExtension.lowercased()),
              !standardized.pathComponents.contains(where: { c in
                  let lower = c.lowercased()
                  guard lower.contains("."), let ext = lower.split(separator: ".").last.map(String.init) else { return false }
                  return Self.blockedAncestorExtensions.contains(ext)
              }),
              let values = try? standardized.resourceValues(forKeys: [.isRegularFileKey, .isPackageKey]),
              values.isPackage != true
        else { return false }
        return values.isRegularFile == true
    }
}

enum MarkdownDocumentBlockKind: Equatable { case heading, paragraph, list, blockQuote, codeBlock, table, image }
struct MarkdownImageBlock: Equatable { let altText: String; let source: String; let resolvedURL: URL?; let isAllowed: Bool }
struct MarkdownListItem: Equatable { let ordinal: Int?; let text: String }
struct MarkdownTableBlock: Equatable { let header: [String]; let rows: [[String]] }

enum MarkdownDocumentBlock: Equatable {
    case heading(level: Int, text: String)
    case paragraph(String)
    case list(items: [MarkdownListItem], ordered: Bool)
    case blockQuote(String)
    case codeBlock(language: String?, code: String)
    case table(MarkdownTableBlock)
    case image(MarkdownImageBlock)

    var kind: MarkdownDocumentBlockKind {
        switch self {
        case .heading: return .heading
        case .paragraph: return .paragraph
        case .list: return .list
        case .blockQuote: return .blockQuote
        case .codeBlock: return .codeBlock
        case .table: return .table
        case .image: return .image
        }
    }
}

nonisolated enum MarkdownDocumentParser {
    private static let imagePattern = try! NSRegularExpression(pattern: #"^\s*!\[([^\]]*)\]\(([^)]+)\)\s*$"#)
    private static let headingPattern = try! NSRegularExpression(pattern: #"^\s*(#{1,6})\s+(.+?)\s*$"#)
    private static let unorderedListPattern = try! NSRegularExpression(pattern: #"^\s*[-*+]\s+(.+?)\s*$"#)
    private static let orderedListPattern = try! NSRegularExpression(pattern: #"^\s*(\d+)\.\s+(.+?)\s*$"#)

    nonisolated static func parse(_ content: String, localRoots: [URL], policy: MarkdownImageSourcePolicy = .v1) -> [MarkdownDocumentBlock] {
        let lines = content.replacingOccurrences(of: "\r\n", with: "\n").components(separatedBy: .newlines)
        var blocks: [MarkdownDocumentBlock] = []
        var index = 0
        while index < lines.count {
            let trimmed = lines[index].trimmingCharacters(in: .whitespacesAndNewlines)
            if trimmed.isEmpty { index += 1; continue }
            if let img = parseStandaloneImage(trimmed, localRoots: localRoots, policy: policy) { blocks.append(.image(img)); index += 1 }
            else if let h = parseHeading(trimmed) { blocks.append(h); index += 1 }
            else if let c = parseCodeBlock(lines: lines, startingAt: index) { blocks.append(.codeBlock(language: c.language, code: c.code)); index = c.nextIndex }
            else if let t = parseTable(lines: lines, startingAt: index) { blocks.append(.table(t.table)); index = t.nextIndex }
            else if let l = parseList(lines: lines, startingAt: index) { blocks.append(.list(items: l.items, ordered: l.ordered)); index = l.nextIndex }
            else if let q = parseBlockQuote(lines: lines, startingAt: index) { blocks.append(.blockQuote(q.text)); index = q.nextIndex }
            else {
                let p = parseParagraph(lines: lines, startingAt: index)
                blocks.append(.paragraph(p.text)); index = p.nextIndex
            }
        }
        if blocks.isEmpty, !content.isEmpty { blocks.append(.paragraph(content)) }
        return blocks
    }

    private static func matchGroups(_ regex: NSRegularExpression, in text: String, count: Int) -> [Substring]? {
        let range = NSRange(text.startIndex..<text.endIndex, in: text)
        guard let m = regex.firstMatch(in: text, range: range) else { return nil }
        var out: [Substring] = []
        for i in 1...count {
            guard let r = Range(m.range(at: i), in: text) else { return nil }
            out.append(text[r])
        }
        return out
    }

    private static func parseStandaloneImage(_ paragraph: String, localRoots: [URL], policy: MarkdownImageSourcePolicy) -> MarkdownImageBlock? {
        guard let g = matchGroups(imagePattern, in: paragraph, count: 2) else { return nil }
        let source = String(g[1])
        let resolved = policy.resolve(source: source, localRoots: localRoots)
        return MarkdownImageBlock(altText: String(g[0]), source: source, resolvedURL: resolved, isAllowed: resolved != nil)
    }

    private static func parseHeading(_ line: String) -> MarkdownDocumentBlock? {
        guard let g = matchGroups(headingPattern, in: line, count: 2) else { return nil }
        return .heading(level: g[0].count, text: String(g[1]).trimmingCharacters(in: .whitespacesAndNewlines))
    }

    private static func parseCodeBlock(lines: [String], startingAt index: Int) -> (language: String?, code: String, nextIndex: Int)? {
        let opener = lines[index].trimmingCharacters(in: .whitespaces)
        guard opener.hasPrefix("```") else { return nil }
        let lang = opener.dropFirst(3).trimmingCharacters(in: .whitespacesAndNewlines)
        var cursor = index + 1
        var codeLines: [String] = []
        while cursor < lines.count {
            if lines[cursor].trimmingCharacters(in: .whitespaces) == "```" {
                return (lang.isEmpty ? nil : lang, codeLines.joined(separator: "\n"), cursor + 1)
            }
            codeLines.append(lines[cursor]); cursor += 1
        }
        return (lang.isEmpty ? nil : lang, codeLines.joined(separator: "\n"), cursor)
    }

    private static func parseTable(lines: [String], startingAt index: Int) -> (table: MarkdownTableBlock, nextIndex: Int)? {
        guard index + 1 < lines.count else { return nil }
        let header = splitTableRow(lines[index])
        guard header.count >= 2, isTableSeparator(lines[index + 1]) else { return nil }
        var rows: [[String]] = []
        var cursor = index + 2
        while cursor < lines.count {
            let row = splitTableRow(lines[cursor])
            guard row.count >= 2 else { break }
            rows.append(row); cursor += 1
        }
        return (MarkdownTableBlock(header: header, rows: rows), cursor)
    }

    private static func parseList(lines: [String], startingAt index: Int) -> (items: [MarkdownListItem], ordered: Bool, nextIndex: Int)? {
        guard let first = parseListItem(lines[index]) else { return nil }
        var items = [first.item]
        var cursor = index + 1
        while cursor < lines.count {
            let line = lines[cursor]
            if line.trimmingCharacters(in: .whitespacesAndNewlines).isEmpty { break }
            if let match = parseListItem(line), match.ordered == first.ordered {
                items.append(match.item); cursor += 1; continue
            }
            guard !line.trimmingCharacters(in: .newlines).isEmpty, line.hasPrefix(" ") || line.hasPrefix("\t"), let last = items.indices.last else { break }
            items[last] = MarkdownListItem(ordinal: items[last].ordinal, text: items[last].text + " " + line.trimmingCharacters(in: .whitespacesAndNewlines))
            cursor += 1
        }
        return (items, first.ordered, cursor)
    }

    private static func parseListItem(_ line: String) -> (item: MarkdownListItem, ordered: Bool)? {
        if let g = matchGroups(orderedListPattern, in: line, count: 2), let ordinal = Int(g[0]) {
            return (MarkdownListItem(ordinal: ordinal, text: String(g[1]).trimmingCharacters(in: .whitespacesAndNewlines)), true)
        }
        if let g = matchGroups(unorderedListPattern, in: line, count: 1) {
            return (MarkdownListItem(ordinal: nil, text: String(g[0]).trimmingCharacters(in: .whitespacesAndNewlines)), false)
        }
        return nil
    }

    private static func parseBlockQuote(lines: [String], startingAt index: Int) -> (text: String, nextIndex: Int)? {
        guard lines[index].trimmingCharacters(in: .whitespaces).hasPrefix(">") else { return nil }
        var quoteLines: [String] = []
        var cursor = index
        while cursor < lines.count {
            let trimmed = lines[cursor].trimmingCharacters(in: .whitespaces)
            guard trimmed.hasPrefix(">") else { break }
            quoteLines.append(trimmed.dropFirst().trimmingCharacters(in: .whitespaces))
            cursor += 1
        }
        return (quoteLines.joined(separator: "\n"), cursor)
    }

    private static func parseParagraph(lines: [String], startingAt index: Int) -> (text: String, nextIndex: Int) {
        var paragraphLines: [String] = []
        var cursor = index
        while cursor < lines.count {
            let trimmed = lines[cursor].trimmingCharacters(in: .whitespacesAndNewlines)
            if trimmed.isEmpty || isStructuralBoundary(lines: lines, at: cursor) { break }
            paragraphLines.append(trimmed); cursor += 1
        }
        return (paragraphLines.joined(separator: " "), cursor)
    }

    private static func isStructuralBoundary(lines: [String], at index: Int) -> Bool {
        let line = lines[index]
        let trimmed = line.trimmingCharacters(in: .whitespacesAndNewlines)
        let wsTrimmed = line.trimmingCharacters(in: .whitespaces)
        return trimmed.isEmpty
            || parseStandaloneImage(trimmed, localRoots: [], policy: .v1) != nil
            || parseHeading(trimmed) != nil
            || wsTrimmed.hasPrefix("```")
            || parseListItem(line) != nil
            || wsTrimmed.hasPrefix(">")
            || (index + 1 < lines.count && splitTableRow(line).count >= 2 && isTableSeparator(lines[index + 1]))
    }

    private static func splitTableRow(_ line: String) -> [String] {
        let trimmed = line.trimmingCharacters(in: .whitespacesAndNewlines)
        guard trimmed.contains("|") else { return [] }
        return trimmed.trimmingCharacters(in: CharacterSet(charactersIn: "|"))
            .split(separator: "|", omittingEmptySubsequences: false)
            .map { $0.trimmingCharacters(in: .whitespaces) }
    }

    private static func isTableSeparator(_ line: String) -> Bool {
        let cells = splitTableRow(line)
        return !cells.isEmpty && cells.allSatisfy {
            let s = $0.replacingOccurrences(of: ":", with: "")
            return !s.isEmpty && s.allSatisfy { $0 == "-" }
        }
    }
}

struct JSONTreeEntry: Equatable { let key: String; let node: JSONTreeNode }

struct JSONTreeNode: Equatable {
    enum Kind: Equatable {
        case object([JSONTreeEntry]), array([JSONTreeNode]), string(String), number(String), boolean(Bool), null
    }

    let path: String
    let kind: Kind

    var collapsedSummary: String {
        switch kind {
        case let .object(e): return "{\(e.count) \(e.count == 1 ? "key" : "keys")}"
        case let .array(e): return "[\(e.count) \(e.count == 1 ? "item" : "items")]"
        case let .string(v): return "\"\(v)\""
        case let .number(v): return v
        case let .boolean(v): return v ? "true" : "false"
        case .null: return "null"
        }
    }

    var isContainer: Bool {
        if case .object = kind { return true }
        if case .array = kind { return true }
        return false
    }

    static func parse(_ raw: String) throws -> JSONTreeNode {
        try build(try JSONSerialization.jsonObject(with: Data(raw.utf8)), path: "$")
    }

    func expansionSeed(maxDepth: Int, depth: Int = 0) -> Set<String> {
        guard isContainer, depth <= maxDepth else { return [] }
        var paths: Set<String> = [path]
        switch kind {
        case let .object(entries): entries.forEach { paths.formUnion($0.node.expansionSeed(maxDepth: maxDepth, depth: depth + 1)) }
        case let .array(elements): elements.forEach { paths.formUnion($0.expansionSeed(maxDepth: maxDepth, depth: depth + 1)) }
        default: break
        }
        return paths
    }

    private static func build(_ value: Any, path: String) throws -> JSONTreeNode {
        switch value {
        case let dict as [String: Any]:
            return JSONTreeNode(path: path, kind: .object(try dict.keys.sorted().map { JSONTreeEntry(key: $0, node: try build(dict[$0] as Any, path: "\(path).\($0)")) }))
        case let arr as [Any]:
            return JSONTreeNode(path: path, kind: .array(try arr.enumerated().map { try build($1, path: "\(path)[\($0)]") }))
        case let s as String: return JSONTreeNode(path: path, kind: .string(s))
        case let n as NSNumber:
            return JSONTreeNode(path: path, kind: CFGetTypeID(n) == CFBooleanGetTypeID() ? .boolean(n.boolValue) : .number(n.stringValue))
        case _ as NSNull: return JSONTreeNode(path: path, kind: .null)
        default: throw NSError(domain: "JSONTreeNode", code: 1, userInfo: [NSLocalizedDescriptionKey: "Unsupported JSON value"])
        }
    }
}

struct ArtifactContentRenderer: View {
    let content: String
    let context: ArtifactRenderContext
    private let preparedPreview: ArtifactPreparedPreview?

    init(content: String, context: ArtifactRenderContext) {
        self.content = content; self.context = context; self.preparedPreview = nil
    }

    init(preparedPreview: ArtifactPreparedPreview, context: ArtifactRenderContext) {
        self.content = preparedPreview.content; self.context = context; self.preparedPreview = preparedPreview
    }

    var body: some View {
        let prepared = preparedPreview ?? ArtifactPreviewPolicy.prepare(content: content, intent: ArtifactPresentationIntent.resolve(content: content, context: context))
        VStack(alignment: .leading, spacing: 12) {
            if let notice = prepared.previewNotice {
                Label(notice.message, systemImage: "scissors")
                    .font(.caption).foregroundStyle(.secondary)
                    .padding(.horizontal, 10).padding(.vertical, 7)
                    .background(Color.secondary.opacity(0.08))
                    .clipShape(RoundedRectangle(cornerRadius: 8, style: .continuous))
                    .textSelection(.enabled)
            }
            switch prepared.intent {
            case .markdownDocument: MarkdownDocumentView(content: prepared.content, localRoots: context.localRoots)
            case .jsonTree:
                if context.artifactName == "proposal_review_summary" { ProposalReviewSummaryArtifactView(rawJSON: prepared.content) }
                else { JSONTreeDocumentView(rawJSON: prepared.content) }
            case .diff: DiffArtifactView(content: prepared.content)
            case .plainText(let monospaced): PlainTextArtifactView(content: prepared.content, monospaced: monospaced)
            }
        }
        .frame(maxWidth: .infinity, alignment: .leading)
    }
}

nonisolated enum ArtifactPresentationIntent: Equatable, Sendable {
    case markdownDocument
    case jsonTree(rescuedFrom: ArtifactFormat?)
    case diff
    case plainText(monospaced: Bool)

    static func resolve(content: String, context: ArtifactRenderContext) -> ArtifactPresentationIntent {
        if (context.format == .markdown || context.format == .report), StructuredPayloadProbe.isTopLevelJSONObjectOrArray(content) {
            return .jsonTree(rescuedFrom: context.format)
        }
        switch context.format {
        case .markdown: return .markdownDocument
        case .json:
            if StructuredPayloadProbe.isTopLevelJSONObjectOrArray(content) { return .jsonTree(rescuedFrom: nil) }
            if StructuredPayloadProbe.looksLikeDiff(content) { return .diff }
            if StructuredPayloadProbe.looksLikeMarkdown(content) { return .markdownDocument }
            return .plainText(monospaced: true)
        case .diff: return .diff
        case .report: return .plainText(monospaced: true)
        }
    }
}

nonisolated struct ArtifactPreparedPreview: Equatable, Sendable {
    let content: String, intent: ArtifactPresentationIntent, previewNotice: ArtifactPreviewNotice?
}

nonisolated struct ArtifactPreviewNotice: Equatable, Sendable {
    let visibleCharacterCount: Int, totalCharacterCount: Int, visibleLineCount: Int, totalLineCount: Int, renderedAsRawText: Bool

    var message: String {
        let stats = "\(visibleLineCount.formatted())/\(totalLineCount.formatted()) lines, \(visibleCharacterCount.formatted())/\(totalCharacterCount.formatted()) characters."
        return renderedAsRawText ? "Large artifact preview is capped and shown as raw text: \(stats)" : "Large artifact preview is capped: \(stats)"
    }
}

nonisolated enum ArtifactPreviewPolicy {
    static let maxRenderedCharacters = 120_000
    static let maxRenderedLines = 2_000
    static let maxJSONTreeCharacters = 80_000

    static func prepare(content: String, intent: ArtifactPresentationIntent) -> ArtifactPreparedPreview {
        let forceRawText: Bool
        if case .jsonTree = intent { forceRawText = content.count > maxJSONTreeCharacters || lineCount(content) > maxRenderedLines }
        else { forceRawText = false }
        let resolvedIntent: ArtifactPresentationIntent = forceRawText ? .plainText(monospaced: true) : intent
        guard let truncated = cappedPrefix(content) else {
            return ArtifactPreparedPreview(content: content, intent: resolvedIntent, previewNotice: nil)
        }
        return ArtifactPreparedPreview(
            content: truncated.content, intent: resolvedIntent,
            previewNotice: ArtifactPreviewNotice(
                visibleCharacterCount: truncated.visibleCharacterCount, totalCharacterCount: truncated.totalCharacterCount,
                visibleLineCount: truncated.visibleLineCount, totalLineCount: truncated.totalLineCount, renderedAsRawText: forceRawText
            )
        )
    }

    private static func cappedPrefix(_ content: String) -> (content: String, visibleCharacterCount: Int, totalCharacterCount: Int, visibleLineCount: Int, totalLineCount: Int)? {
        var cursor = content.startIndex, visibleCharacters = 0, visibleLines = content.isEmpty ? 0 : 1
        while cursor < content.endIndex {
            if visibleCharacters >= maxRenderedCharacters || visibleLines > maxRenderedLines { break }
            let ch = content[cursor]
            if ch.isNewline, visibleLines == maxRenderedLines { break }
            visibleCharacters += 1
            if ch.isNewline { visibleLines += 1 }
            content.formIndex(after: &cursor)
        }
        guard cursor < content.endIndex else { return nil }
        return (String(content[..<cursor]), visibleCharacters, content.count, visibleLines, lineCount(content))
    }

    private static func lineCount(_ content: String) -> Int {
        content.isEmpty ? 0 : content.reduce(into: 1) { if $1.isNewline { $0 += 1 } }
    }
}

nonisolated enum StructuredPayloadProbe {
    nonisolated private static let maxSynchronousJSONParseBytes = 80_000
    nonisolated private static let maxProbeCharacters = 16_000

    static func isTopLevelJSONObjectOrArray(_ content: String) -> Bool {
        guard let first = content.first(where: { !$0.isWhitespace }), first == "{" || first == "[",
              let last = content.reversed().first(where: { !$0.isWhitespace }),
              (first == "{" && last == "}") || (first == "[" && last == "]")
        else { return false }
        if content.utf8.count > maxSynchronousJSONParseBytes { return true }
        guard let data = content.data(using: .utf8), let obj = try? JSONSerialization.jsonObject(with: data) else { return false }
        return obj is [String: Any] || obj is [Any]
    }

    static func looksLikeMarkdown(_ content: String) -> Bool {
        var evidence = 0
        for line in sampledLines(content) {
            if line.isEmpty { continue }
            if line.hasPrefix("# ") || line.hasPrefix("## ") || line.hasPrefix("### ") || line.hasPrefix("```") || line.hasPrefix("> ") { return true }
            if line.hasPrefix("- ") || line.hasPrefix("* ") { evidence += 1 }
            if line.contains("](") || line.contains("**") || line.contains("`") { evidence += 1 }
            if line.filter({ $0 == "|" }).count >= 2 { evidence += 1 }
            if evidence >= 2 { return true }
        }
        return false
    }

    static func looksLikeDiff(_ content: String) -> Bool {
        sampledLines(content).contains {
            $0.hasPrefix("diff --git ") || $0.hasPrefix("@@ ") || $0.hasPrefix("+++ ") || $0.hasPrefix("--- ")
        }
    }

    private static func sampledLines(_ content: String) -> [String] {
        let prefix = content.count > maxProbeCharacters ? String(content.prefix(maxProbeCharacters)) : content
        return prefix.replacingOccurrences(of: "\r\n", with: "\n")
            .split(separator: "\n", omittingEmptySubsequences: false).prefix(40)
            .map { $0.trimmingCharacters(in: .whitespaces) }
    }
}

struct MarkdownDocumentView: View {
    let content: String
    let localRoots: [URL]
    let loadSynchronously: Bool
    @State private var blocks: [MarkdownDocumentBlock]
    @State private var isLoadingBlocks: Bool

    init(content: String, localRoots: [URL], loadSynchronously: Bool = false) {
        self.content = content; self.localRoots = localRoots; self.loadSynchronously = loadSynchronously
        _blocks = State(initialValue: loadSynchronously ? MarkdownDocumentParser.parse(content, localRoots: localRoots) : [])
        _isLoadingBlocks = State(initialValue: !loadSynchronously)
    }

    var body: some View {
        Group {
            if isLoadingBlocks {
                VStack(alignment: .leading, spacing: 12) {
                    ForgeSkeleton.headline(width: 200)
                    ForgeSkeleton.text(width: nil); ForgeSkeleton.text(width: nil); ForgeSkeleton.text(width: 250)
                }.frame(maxWidth: .infinity, alignment: .leading).padding()
            } else {
                LazyVStack(alignment: .leading, spacing: 18) {
                    ForEach(blocks.indices, id: \.self) { index in
                        MarkdownDocumentBlockView(block: blocks[index]).id(index)
                    }
                }
            }
        }
        .frame(maxWidth: .infinity, alignment: .leading)
        .task(id: renderTaskKey) {
            if loadSynchronously {
                blocks = MarkdownDocumentParser.parse(content, localRoots: localRoots)
                isLoadingBlocks = false
            } else {
                isLoadingBlocks = true
                blocks = await MarkdownDocumentLoader.load(content: content, localRoots: localRoots)
                isLoadingBlocks = false
            }
        }
    }

    private var renderTaskKey: Int {
        var h = Hasher(); h.combine(content); localRoots.forEach { h.combine($0.path) }; return h.finalize()
    }
}

enum MarkdownDocumentLoader {
    nonisolated static func load(content: String, localRoots: [URL]) async -> [MarkdownDocumentBlock] {
        await Task.detached(priority: .userInitiated) { MarkdownDocumentParser.parse(content, localRoots: localRoots) }.value
    }
}

private struct MarkdownDocumentBlockView: View {
    let block: MarkdownDocumentBlock

    var body: some View {
        switch block {
        case let .heading(level, text): MarkdownRichTextBlockView(content: text, role: .heading(level))
        case let .paragraph(text): MarkdownRichTextBlockView(content: text, role: .body)
        case let .list(items, ordered): MarkdownListBlockView(items: items, ordered: ordered)
        case let .blockQuote(text): MarkdownBlockQuoteView(text: text)
        case let .codeBlock(language, code): MarkdownCodeBlockView(language: language, code: code)
        case let .table(table): MarkdownTableView(table: table)
        case let .image(imageBlock): MarkdownImageBlockView(block: imageBlock)
        }
    }
}

private enum MarkdownTextRole { case heading(Int), body, listItem, blockQuote, codeBlock, tableHeader, tableCell }

private enum MarkdownAttributedStringBuilder {
    static func build(markdown: String, role: MarkdownTextRole) -> NSAttributedString {
        if case .codeBlock = role { return NSAttributedString(string: markdown, attributes: baseAttributes(for: .codeBlock)) }
        guard let attributed = try? AttributedString(markdown: markdown, options: .init(interpretedSyntax: .full)) else {
            return NSAttributedString(string: markdown, attributes: baseAttributes(for: role))
        }
        let mutable = NSMutableAttributedString()
        for run in attributed.runs {
            let text = String(attributed[run.range].characters)
            guard !text.isEmpty else { continue }
            var attrs = baseAttributes(for: role)
            let intent = run.inlinePresentationIntent
            attrs[.font] = font(for: role, inlineIntent: intent)
            attrs[.foregroundColor] = foregroundColor(for: role, link: run.link)
            if let link = run.link, ["https", "http"].contains(link.scheme?.lowercased() ?? "") {
                attrs[.link] = link
                attrs[.underlineStyle] = NSUnderlineStyle.single.rawValue
            }
            if intent?.contains(.code) == true { attrs[.backgroundColor] = NSColor.controlBackgroundColor }
            mutable.append(NSAttributedString(string: text, attributes: attrs))
        }
        return mutable.length == 0 ? NSAttributedString(string: markdown, attributes: baseAttributes(for: role)) : mutable
    }

    private static func baseAttributes(for role: MarkdownTextRole) -> [NSAttributedString.Key: Any] {
        [.font: font(for: role, inlineIntent: nil), .foregroundColor: foregroundColor(for: role, link: nil), .paragraphStyle: paragraphStyle(for: role)]
    }

    private static func paragraphStyle(for role: MarkdownTextRole) -> NSParagraphStyle {
        let style = NSMutableParagraphStyle()
        style.lineBreakMode = .byWordWrapping
        let (line, para): (CGFloat, CGFloat) = {
            switch role {
            case let .heading(level): return (3, level <= 2 ? 8 : 6)
            case .body: return (4, 10)
            case .listItem: return (4, 4)
            case .blockQuote: return (4, 6)
            case .codeBlock, .tableHeader, .tableCell: return (2, 0)
            }
        }()
        style.lineSpacing = line; style.paragraphSpacing = para
        return style
    }

    private static func font(for role: MarkdownTextRole, inlineIntent: InlinePresentationIntent?) -> NSFont {
        let baseFont: NSFont
        switch role {
        case let .heading(level):
            let size: CGFloat = level == 1 ? 28 : level == 2 ? 24 : level == 3 ? 20 : 17
            baseFont = .systemFont(ofSize: size, weight: .semibold)
        case .body, .listItem, .blockQuote, .tableCell: baseFont = .systemFont(ofSize: 14)
        case .tableHeader: baseFont = .systemFont(ofSize: 13, weight: .semibold)
        case .codeBlock: baseFont = .monospacedSystemFont(ofSize: 13, weight: .regular)
        }
        guard let inlineIntent else { return baseFont }
        if inlineIntent.contains(.code) {
            return .monospacedSystemFont(ofSize: max(baseFont.pointSize - 1, 12), weight: inlineIntent.contains(.stronglyEmphasized) ? .semibold : .regular)
        }
        var f = baseFont
        if inlineIntent.contains(.stronglyEmphasized) { f = NSFontManager.shared.convert(f, toHaveTrait: .boldFontMask) }
        if inlineIntent.contains(.emphasized) { f = NSFontManager.shared.convert(f, toHaveTrait: .italicFontMask) }
        return f
    }

    private static func foregroundColor(for role: MarkdownTextRole, link: URL?) -> NSColor {
        if link != nil { return .linkColor }
        if case .blockQuote = role { return .secondaryLabelColor }
        return .labelColor
    }
}

private struct MarkdownRichTextBlockView: View {
    let content: String, role: MarkdownTextRole
    var body: some View {
        MarkdownDocumentTextView(attributedString: MarkdownAttributedStringBuilder.build(markdown: content, role: role), backgroundColor: .clear)
            .frame(maxWidth: .infinity, alignment: .leading)
    }
}

private struct MarkdownListBlockView: View {
    let items: [MarkdownListItem], ordered: Bool
    var body: some View {
        VStack(alignment: .leading, spacing: 8) {
            ForEach(Array(items.enumerated()), id: \.offset) { index, item in
                HStack(alignment: .top, spacing: 12) {
                    Text(ordered ? "\(item.ordinal ?? (index + 1))." : "•")
                        .font(.system(size: 13, weight: .semibold, design: .rounded))
                        .foregroundStyle(.secondary).frame(width: 28, alignment: .trailing)
                    MarkdownRichTextBlockView(content: item.text, role: .listItem)
                }
            }
        }
    }
}

private struct MarkdownBlockQuoteView: View {
    let text: String
    var body: some View {
        HStack(alignment: .top, spacing: 12) {
            RoundedRectangle(cornerRadius: 999, style: .continuous).fill(Color.secondary.opacity(0.35)).frame(width: 4)
            MarkdownRichTextBlockView(content: text, role: .blockQuote)
        }.padding(.vertical, 2)
    }
}

private struct MarkdownCodeBlockView: View {
    let language: String?, code: String
    var body: some View {
        VStack(alignment: .leading, spacing: 8) {
            if let language, !language.isEmpty { Text(language.uppercased()).font(.caption.monospaced()).foregroundStyle(.secondary) }
            MarkdownDocumentTextView(attributedString: MarkdownAttributedStringBuilder.build(markdown: code, role: .codeBlock), backgroundColor: NSColor.controlBackgroundColor)
                .frame(maxWidth: .infinity, alignment: .leading).padding(12)
                .background(Color.secondary.opacity(0.08)).clipShape(RoundedRectangle(cornerRadius: 12, style: .continuous))
        }
    }
}

private struct MarkdownTableView: View {
    let table: MarkdownTableBlock
    var body: some View {
        VStack(alignment: .leading, spacing: 0) {
            Grid(alignment: .leading, horizontalSpacing: 0, verticalSpacing: 0) {
                GridRow {
                    ForEach(Array(table.header.enumerated()), id: \.offset) { _, cell in
                        tableCell(content: cell, role: .tableHeader, fill: Color.secondary.opacity(0.08))
                    }
                }
                ForEach(Array(table.rows.enumerated()), id: \.offset) { rowIndex, row in
                    GridRow {
                        ForEach(Array(row.enumerated()), id: \.offset) { _, cell in
                            tableCell(content: cell, role: .tableCell, fill: rowIndex.isMultiple(of: 2) ? Color.clear : Color.secondary.opacity(0.03))
                        }
                    }
                }
            }
        }
        .overlay(RoundedRectangle(cornerRadius: 10, style: .continuous).stroke(Color.secondary.opacity(0.15), lineWidth: 1))
        .clipShape(RoundedRectangle(cornerRadius: 10, style: .continuous))
    }

    private func tableCell(content: String, role: MarkdownTextRole, fill: Color) -> some View {
        MarkdownDocumentTextView(attributedString: MarkdownAttributedStringBuilder.build(markdown: content, role: role), backgroundColor: .clear)
            .frame(maxWidth: .infinity, alignment: .leading).padding(.horizontal, 12).padding(.vertical, 10).background(fill)
            .overlay(alignment: .bottom) { Rectangle().fill(Color.secondary.opacity(0.12)).frame(height: 1) }
    }
}

private struct MarkdownDocumentTextView: NSViewRepresentable {
    let attributedString: NSAttributedString
    let backgroundColor: NSColor

    func makeNSView(context: Context) -> MarkdownIntrinsicTextView {
        let tv = MarkdownIntrinsicTextView()
        tv.drawsBackground = backgroundColor.alphaComponent > 0.001; tv.backgroundColor = backgroundColor
        tv.isEditable = false; tv.isSelectable = true; tv.isRichText = true; tv.importsGraphics = false; tv.usesFindBar = false
        tv.textContainerInset = .zero
        tv.textContainer?.lineFragmentPadding = 0
        tv.textContainer?.widthTracksTextView = true
        tv.textContainer?.containerSize = NSSize(width: 1, height: CGFloat.greatestFiniteMagnitude)
        tv.isHorizontallyResizable = false; tv.isVerticallyResizable = true
        tv.maxSize = NSSize(width: CGFloat.greatestFiniteMagnitude, height: CGFloat.greatestFiniteMagnitude)
        tv.linkTextAttributes = [.foregroundColor: NSColor.linkColor, .underlineStyle: NSUnderlineStyle.single.rawValue]
        tv.applyAttributedStringIfNeeded(attributedString)
        return tv
    }

    func updateNSView(_ nsView: MarkdownIntrinsicTextView, context: Context) {
        nsView.drawsBackground = backgroundColor.alphaComponent > 0.001; nsView.backgroundColor = backgroundColor
        if nsView.applyAttributedStringIfNeeded(attributedString) { nsView.scheduleIntrinsicSizeInvalidation() }
    }
}

enum MarkdownTextViewUpdatePolicy {
    static func needsAttributedStringUpdate(current: NSAttributedString?, incoming: NSAttributedString) -> Bool {
        current.map { !$0.isEqual(to: incoming) } ?? true
    }

    static func shouldInvalidateLayout(previousWidth: CGFloat?, newWidth: CGFloat, tolerance: CGFloat = 0.5) -> Bool {
        previousWidth.map { abs($0 - newWidth) > tolerance } ?? true
    }
}

private final class MarkdownIntrinsicTextView: NSTextView {
    private var lastMeasuredWidth: CGFloat?
    private var intrinsicInvalidationScheduled = false

    override var intrinsicContentSize: NSSize {
        guard let textContainer, let layoutManager else { return NSSize(width: NSView.noIntrinsicMetric, height: 0) }
        layoutManager.ensureLayout(for: textContainer)
        return NSSize(width: NSView.noIntrinsicMetric, height: ceil(layoutManager.usedRect(for: textContainer).height + textContainerInset.height * 2))
    }

    override func setFrameSize(_ newSize: NSSize) {
        super.setFrameSize(newSize)
        textContainer?.containerSize = NSSize(width: max(newSize.width, 1), height: CGFloat.greatestFiniteMagnitude)
        if MarkdownTextViewUpdatePolicy.shouldInvalidateLayout(previousWidth: lastMeasuredWidth, newWidth: newSize.width) {
            lastMeasuredWidth = newSize.width
            scheduleIntrinsicSizeInvalidation()
        }
    }

    @discardableResult
    func applyAttributedStringIfNeeded(_ attributedString: NSAttributedString) -> Bool {
        let current = textStorage?.copy() as? NSAttributedString
        guard MarkdownTextViewUpdatePolicy.needsAttributedStringUpdate(current: current, incoming: attributedString) else { return false }
        textStorage?.setAttributedString(attributedString)
        return true
    }

    func scheduleIntrinsicSizeInvalidation() {
        guard !intrinsicInvalidationScheduled else { return }
        intrinsicInvalidationScheduled = true
        DispatchQueue.main.async { [weak self] in
            guard let self else { return }
            self.intrinsicInvalidationScheduled = false
            self.invalidateIntrinsicContentSize()
        }
    }
}

private struct MarkdownImageBlockView: View {
    let block: MarkdownImageBlock
    var body: some View {
        if let url = block.resolvedURL, let image = NSImage(contentsOf: url) {
            VStack(alignment: .leading, spacing: 6) {
                Image(nsImage: image).resizable().scaledToFit().frame(maxHeight: 320).clipShape(RoundedRectangle(cornerRadius: 10, style: .continuous))
                if !block.altText.isEmpty { Text(block.altText).font(.caption).foregroundStyle(.secondary) }
            }
        } else {
            HStack(alignment: .top, spacing: 8) {
                Image(systemName: block.isAllowed ? "photo" : "photo.badge.exclamationmark")
                    .foregroundStyle(block.isAllowed ? AnyShapeStyle(.secondary) : AnyShapeStyle(Color.orange))
                VStack(alignment: .leading, spacing: 4) {
                    Text(block.altText.isEmpty ? "Image" : block.altText).font(.caption.bold())
                    Text(block.source).font(.caption.monospaced()).foregroundStyle(.secondary)
                }
            }
            .padding(10).frame(maxWidth: .infinity, alignment: .leading)
            .background(Color.secondary.opacity(0.08)).clipShape(RoundedRectangle(cornerRadius: 10, style: .continuous))
        }
    }
}

struct JSONTreeDocumentView: View {
    let rawJSON: String
    @State private var expandedPaths: Set<String>
    private let parsedRoot: JSONTreeNode?

    init(rawJSON: String) {
        self.rawJSON = rawJSON
        let parsedRoot = try? JSONTreeNode.parse(rawJSON)
        self.parsedRoot = parsedRoot
        self._expandedPaths = State(initialValue: parsedRoot?.expansionSeed(maxDepth: rawJSON.count <= 4_096 ? 1 : 0) ?? [])
    }

    var body: some View {
        if let parsedRoot {
            JSONTreeNodeView(node: parsedRoot, key: nil, depth: 0, expandedPaths: $expandedPaths)
                .frame(maxWidth: .infinity, alignment: .leading)
        } else {
            VStack(alignment: .leading, spacing: 8) {
                Label("JSON parse failed", systemImage: "exclamationmark.triangle").font(.caption).foregroundStyle(Color.orange)
                PlainTextArtifactView(content: rawJSON, monospaced: true)
            }
        }
    }
}

private struct ProposalReviewSummaryArtifactView: View {
    let rawJSON: String
    private let presentation: ProposalReviewSummaryPresentation?

    init(rawJSON: String) {
        self.rawJSON = rawJSON
        self.presentation = ProposalReviewSummaryPresentation.parse(rawJSON)
    }

    var body: some View {
        VStack(alignment: .leading, spacing: 14) {
            if let p = presentation {
                VStack(alignment: .leading, spacing: 10) {
                    HStack(spacing: 10) {
                        Text(p.pass ? "Approved" : "Blocked").font(.headline)
                        Text("Blockers: \(p.blockerCount)").foregroundStyle(.secondary)
                    }
                    if let summary = p.summary { Text(summary).foregroundStyle(.primary) }
                    proposalSection("Blocking Issues", items: p.blockingIssues)
                    proposalSection("Blocking Required Changes", items: p.blockingRequiredChanges)
                    proposalSection("Advisory Follow-Ups", items: p.advisoryFollowUps)
                    proposalSection("Recurring Themes", items: p.recurringThemes)
                }
                .padding(12).background(Color.secondary.opacity(0.08)).clipShape(RoundedRectangle(cornerRadius: 10, style: .continuous))
            }
            DisclosureGroup("Raw JSON") { JSONTreeDocumentView(rawJSON: rawJSON).padding(.top, 8) }
        }
    }

    @ViewBuilder
    private func proposalSection(_ title: String, items: [String]) -> some View {
        if !items.isEmpty {
            VStack(alignment: .leading, spacing: 6) {
                Text(title).font(.subheadline.weight(.semibold))
                ForEach(items, id: \.self) { Text("• \($0)").frame(maxWidth: .infinity, alignment: .leading).textSelection(.enabled) }
            }
        }
    }
}

struct ProposalReviewSummaryPresentation: Equatable {
    let pass: Bool, blockerCount: Int, summary: String?
    let blockingIssues: [String], blockingRequiredChanges: [String], advisoryFollowUps: [String], recurringThemes: [String]

    static func parse(_ rawJSON: String) -> ProposalReviewSummaryPresentation? {
        guard let data = rawJSON.data(using: .utf8),
              let obj = try? JSONSerialization.jsonObject(with: data) as? [String: Any],
              let pass = obj["pass"] as? Bool, let blockerCount = obj["blocker_count"] as? Int
        else { return nil }
        return ProposalReviewSummaryPresentation(
            pass: pass, blockerCount: blockerCount, summary: obj["summary"] as? String,
            blockingIssues: renderJSONArray(obj["blocking_issues"]),
            blockingRequiredChanges: renderJSONArray(obj["blocking_required_changes"] ?? obj["required_changes"]),
            advisoryFollowUps: renderJSONArray(obj["advisory_follow_ups"]),
            recurringThemes: renderJSONArray(obj["recurring_themes"])
        )
    }

    nonisolated private static func renderJSONArray(_ value: Any?) -> [String] {
        (value as? [Any])?.compactMap(renderJSONValue) ?? []
    }

    nonisolated private static func renderJSONValue(_ value: Any) -> String? {
        if let s = value as? String {
            let trimmed = s.trimmingCharacters(in: .whitespacesAndNewlines)
            return trimmed.isEmpty ? nil : trimmed
        }
        if let dict = value as? [String: Any] {
            if let id = dict["id"] as? String, !id.isEmpty {
                if let summary = dict["summary"] as? String, !summary.isEmpty { return "\(id): \(summary)" }
                return id
            }
            if let data = try? JSONSerialization.data(withJSONObject: dict, options: [.sortedKeys]),
               let string = String(data: data, encoding: .utf8) { return string }
        }
        return String(describing: value)
    }
}

private struct JSONTreeNodeView: View {
    let node: JSONTreeNode, key: String?, depth: Int
    @Binding var expandedPaths: Set<String>

    var body: some View {
        Group {
            switch node.kind {
            case let .object(entries):
                containerGroup(items: entries.map { ($0.key, $0.node) })
            case let .array(elements):
                containerGroup(items: elements.enumerated().map { ("[\($0.offset)]", $0.element) })
            case let .string(v): JSONTreeLabel(key: key, valueSummary: "\"\(v)\"", valueColor: .green)
            case let .number(v): JSONTreeLabel(key: key, valueSummary: v, valueColor: .blue)
            case let .boolean(v): JSONTreeLabel(key: key, valueSummary: v ? "true" : "false", valueColor: .orange)
            case .null: JSONTreeLabel(key: key, valueSummary: "null", valueColor: .secondary)
            }
        }
        .padding(.leading, CGFloat(depth) * 14)
    }

    private func containerGroup(items: [(String, JSONTreeNode)]) -> some View {
        DisclosureGroup(isExpanded: expansionBinding) {
            VStack(alignment: .leading, spacing: 6) {
                ForEach(Array(items.enumerated()), id: \.offset) { _, item in
                    JSONTreeNodeView(node: item.1, key: item.0, depth: depth + 1, expandedPaths: $expandedPaths)
                }
            }.padding(.top, 6)
        } label: {
            JSONTreeLabel(key: key, valueSummary: node.collapsedSummary, valueColor: .secondary)
        }
    }

    private var expansionBinding: Binding<Bool> {
        Binding(
            get: { expandedPaths.contains(node.path) },
            set: { if $0 { expandedPaths.insert(node.path) } else { expandedPaths.remove(node.path) } }
        )
    }
}

private struct JSONTreeLabel: View {
    let key: String?, valueSummary: String, valueColor: Color
    var body: some View {
        HStack(alignment: .firstTextBaseline, spacing: 8) {
            if let key { Text(key).font(.system(.body, design: .monospaced)).foregroundStyle(.primary) }
            Text(valueSummary).font(.system(.body, design: .monospaced)).foregroundStyle(valueColor)
            Spacer(minLength: 0)
        }.textSelection(.enabled)
    }
}

struct PlainTextArtifactView: View {
    let content: String, monospaced: Bool
    var body: some View {
        Text(content).frame(maxWidth: .infinity, alignment: .leading).textSelection(.enabled).font(monospaced ? .body.monospaced() : .body)
    }
}

struct DiffArtifactView: View {
    let content: String
    var body: some View {
        VStack(alignment: .leading, spacing: 1) {
            ForEach(Array(content.components(separatedBy: .newlines).enumerated()), id: \.offset) { _, line in
                Text(line).font(.body.monospaced())
                    .foregroundStyle(line.hasPrefix("+") ? .green : line.hasPrefix("-") ? .red : line.hasPrefix("@@") ? .blue : .primary)
                    .background(line.hasPrefix("+") ? Color.green.opacity(0.1) : line.hasPrefix("-") ? Color.red.opacity(0.1) : .clear)
                    .frame(maxWidth: .infinity, alignment: .leading)
            }
        }.textSelection(.enabled)
    }
}

enum ArtifactInspectorSkillTruthFormatter {
    static func compactSummary(_ summary: String) -> String? {
        let compacted = summary.components(separatedBy: .whitespacesAndNewlines).filter { !$0.isEmpty }.joined(separator: " ")
        guard !compacted.isEmpty else { return nil }
        return compacted.count > 221 ? String(compacted.prefix(220)) + "…" : compacted
    }
}
