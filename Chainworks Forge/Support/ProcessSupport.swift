import Foundation

enum ProcessSupport {
    nonisolated static func which(_ executable: String) -> String? {
        resolveExecutable(executable)
    }

    nonisolated static func resolveExecutable(
        _ executable: String,
        basePath: String? = ProcessInfo.processInfo.environment["PATH"],
        additionalSearchDirectories: [String] = []
    ) -> String? {
        if executable.hasPrefix("/") {
            return FileManager.default.isExecutableFile(atPath: executable) ? executable : nil
        }

        let pathDirectories = (basePath ?? "")
            .split(separator: ":")
            .map(String.init)
        let preferredDirectories = [
            "\(NSHomeDirectory())/.local/bin",
            "\(NSHomeDirectory())/.npm-global/bin",
            "/opt/homebrew/bin",
            "/usr/local/bin",
            "/usr/bin",
            "/bin",
            "/usr/sbin",
            "/sbin"
        ]

        var searchDirectories: [String] = []
        for directory in additionalSearchDirectories + preferredDirectories + pathDirectories
        where !directory.isEmpty && !searchDirectories.contains(directory) {
            searchDirectories.append(directory)
        }

        for directory in searchDirectories {
            let candidate = URL(fileURLWithPath: directory, isDirectory: true)
                .appendingPathComponent(executable)
                .path
            if FileManager.default.isExecutableFile(atPath: candidate) {
                return candidate
            }
        }

        return nil
    }
}
