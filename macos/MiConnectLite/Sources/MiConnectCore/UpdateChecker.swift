import Foundation

public enum AppMetadata {
    public static let fallbackVersion = "0.3.0"
    public static let githubRepoURL = URL(string: "https://github.com/CakeAL/mi-connect-lite")!
    public static let githubReleasesURL = URL(string: "https://github.com/CakeAL/mi-connect-lite/releases")!
    public static let latestReleaseAPIURL = URL(
        string: "https://api.github.com/repos/CakeAL/mi-connect-lite/releases/latest"
    )!

    public static var currentVersion: String {
        let raw = Bundle.main.infoDictionary?["CFBundleShortVersionString"] as? String
        let trimmed = raw?.trimmingCharacters(in: .whitespacesAndNewlines) ?? ""
        return trimmed.isEmpty ? fallbackVersion : trimmed
    }
}

public struct GitHubRelease: Decodable, Sendable, Equatable {
    public let tagName: String
    public let name: String?
    public let htmlUrl: String
    public let publishedAt: String?

    enum CodingKeys: String, CodingKey {
        case tagName = "tag_name"
        case name
        case htmlUrl = "html_url"
        case publishedAt = "published_at"
    }
}

public enum UpdateCheckState: Equatable, Sendable {
    case idle
    case checking
    case upToDate(currentVersion: String, latestTag: String?)
    case updateAvailable(latestVersion: String, releaseURL: URL, title: String?)
    case failed(String)
}

public func compareSemanticVersions(_ lhs: String, _ rhs: String) -> ComparisonResult {
    RustCore.compareVersions(lhs, rhs)
}

public enum UpdateChecker {
    public static func checkLatestRelease(
        currentVersion: String = AppMetadata.currentVersion
    ) async -> UpdateCheckState {
        var request = URLRequest(url: AppMetadata.latestReleaseAPIURL)
        request.httpMethod = "GET"
        request.timeoutInterval = 10
        request.setValue("application/vnd.github+json", forHTTPHeaderField: "Accept")
        request.setValue("MiConnectLite/\(currentVersion)", forHTTPHeaderField: "User-Agent")

        let session = URLSession(configuration: .ephemeral)
        defer { session.invalidateAndCancel() }

        do {
            let (data, response) = try await session.data(for: request)
            guard let http = response as? HTTPURLResponse else {
                return .failed("GitHub 响应格式异常")
            }
            let body = String(decoding: data, as: UTF8.self)
            let evaluated = try RustCore.evaluateReleaseResponse(
                status: http.statusCode,
                body: body,
                currentVersion: currentVersion
            )
            switch evaluated.state {
            case "update_available":
                let version = evaluated.latestVersion ?? ""
                let url = evaluated.releaseUrl.flatMap(URL.init(string:)) ?? AppMetadata.githubReleasesURL
                return .updateAvailable(
                    latestVersion: version,
                    releaseURL: url,
                    title: evaluated.title
                )
            case "up_to_date":
                return .upToDate(currentVersion: currentVersion, latestTag: evaluated.latestTag)
            default:
                return .failed(evaluated.message ?? "检查更新失败（HTTP \(http.statusCode)）")
            }
        } catch {
            return .failed("无法连接 GitHub：\(error.localizedDescription)")
        }
    }
}
