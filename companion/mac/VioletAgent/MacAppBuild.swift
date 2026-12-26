// Building a Violet app on this Mac without Codex's tools: `./build NAME` in an app workspace (tools/agent_build.py),
// which compiles the app's Rust, checks the program is one the phone can load, and writes the one file the phone
// installs. The Mac's chat uses it to check what ChatGPT wrote; a paired phone's model uses it to build the app in its
// own workspace before installing it.
import Foundation

enum MacAppBuild {
    struct Result { let ok: Bool; let path: String?; let seconds: Double; let error: String }

    /// a Python new enough for the build tools (hermetic toolchain first, then checkout venv, uv, or Homebrew)
    static var python: String? {
        HermeticToolchain.shared.pythonExecutable
            ?? Emulator.python(in: AppDelegate.shared.effectiveLocalRepo ?? AppDelegate.shared.repo)
    }

    /// Build `name` inside `folder`, off the main thread.
    /// Prefers running `<localRepo>/tools/agent_build.py build <name> <folder>` directly via `Emulator.python(in:)`,
    /// falling back to `/bin/sh <folder>/build <name>` only after `CapabilityPathValidator.validateWorkspacePath`.
    /// `arch`: the phone's ("aarch64" or "aarch32"); nil builds for the default one.
    static func run(
        _ name: String,
        in folder: URL,
        phoneKey: String? = nil,
        workspace: URL? = nil,
        arch: String? = nil
    ) async -> Result {
        let cleanName: String
        do {
            cleanName = try CapabilityPathValidator.validateAppName(name)
        } catch {
            return Result(ok: false, path: nil, seconds: 0, error: error.localizedDescription)
        }

        let (supportDir, effectiveRepo, fallbackRepo) = await MainActor.run {
            (AppDelegate.shared.support, AppDelegate.shared.effectiveLocalRepo, AppDelegate.shared.repo)
        }

        let validatedFolder: URL
        do {
            let ctx = CapabilityPathValidator.Context(
                supportDirectory: supportDir,
                activeWorkspace: workspace,
                activePhoneKey: phoneKey
            )
            validatedFolder = try CapabilityPathValidator.validateWorkspacePath(folder.path, context: ctx)
        } catch {
            return Result(ok: false, path: nil, seconds: 0, error: error.localizedDescription)
        }

        let fm = FileManager.default
        let buildRepo = [effectiveRepo, fallbackRepo]
            .compactMap { $0 }
            .first { fm.fileExists(atPath: $0.appendingPathComponent("tools/agent_build.py").path) }
        let pythonPath = Emulator.python(in: buildRepo)

        return await withCheckedContinuation { done in
            DispatchQueue.global(qos: .userInitiated).async {
                let fm = FileManager.default
                let p = Process()
                let resolvedPython = HermeticToolchain.shared.pythonExecutable ?? pythonPath
                let buildScript = validatedFolder.appendingPathComponent("build")
                let scriptText = (try? String(contentsOf: buildScript, encoding: .utf8)) ?? ""
                if let buildRepo, let resolvedPython,
                   !fm.fileExists(atPath: buildScript.path) || scriptText.contains("tools/agent_build.py") {
                    let script = buildRepo.appendingPathComponent("tools/agent_build.py")
                    p.executableURL = URL(fileURLWithPath: resolvedPython)
                    p.arguments = [script.path, "build", cleanName, validatedFolder.path]
                } else {
                    p.executableURL = URL(fileURLWithPath: "/bin/sh")
                    p.arguments = [buildScript.path, cleanName]
                }
                p.currentDirectoryURL = validatedFolder
                var env = HermeticToolchain.shared.buildEnvironment(
                    base: ProcessInfo.processInfo.environment,
                    workspace: validatedFolder,
                    support: supportDir
                )
                if let resolvedPython { env["VIOLET_HOST_PYTHON"] = resolvedPython }
                env["PYTHONDONTWRITEBYTECODE"] = "1"
                if let arch { env["VIOLET_ARCH"] = arch }
                let parts = (env["PATH"] ?? "/usr/bin:/bin").split(separator: ":").map(String.init)
                let extras = ["/opt/homebrew/bin", "/usr/local/bin"].filter { !parts.contains($0) }
                if !extras.isEmpty {
                    env["PATH"] = ((env["VIOLET_TOOLCHAIN_DIR"] ?? "").isEmpty ? extras + parts : parts + extras).joined(separator: ":")
                }
                p.environment = env
                let out = Pipe()
                p.standardOutput = out
                p.standardError = out
                do { try p.run() } catch {
                    return done.resume(returning: Result(ok: false, path: nil, seconds: 0, error: error.localizedDescription))
                }
                let data = out.fileHandleForReading.readDataToEndOfFile()
                p.waitUntilExit()
                let text = String(decoding: data, as: UTF8.self)
                let last = text.split(whereSeparator: \.isNewline)
                    .map { $0.trimmingCharacters(in: .whitespacesAndNewlines) }
                    .last(where: { !$0.isEmpty }) ?? ""
                if let json = try? JSONSerialization.jsonObject(with: Data(last.utf8)) as? [String: Any],
                   json["ok"] as? Bool == true {
                    done.resume(returning: Result(
                        ok: true,
                        path: json["path"] as? String,
                        seconds: json["seconds"] as? Double ?? 0,
                        error: ""
                    ))
                } else {
                    // The compiler's words, without the status line after them.
                    let report = last.hasPrefix("{") ? text.replacingOccurrences(of: last, with: "") : text
                    done.resume(returning: Result(ok: false, path: nil, seconds: 0, error: String(report.suffix(4000))))
                }
            }
        }
    }
}
