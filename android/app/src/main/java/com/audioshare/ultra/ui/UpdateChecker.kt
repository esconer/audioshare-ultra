package com.audioshare.ultra.ui

import android.app.DownloadManager
import android.content.ActivityNotFoundException
import android.content.Context
import android.content.Intent
import android.content.pm.PackageManager
import android.net.Uri
import android.os.Build
import android.os.Environment
import androidx.compose.runtime.Immutable
import org.json.JSONObject
import java.io.ByteArrayOutputStream
import java.io.IOException
import java.net.HttpURLConnection
import java.net.URL
import java.nio.charset.StandardCharsets

@Immutable
data class UpdateAsset(
    val name: String,
    val url: String,
    val sha256: String,
    val size: Long
)

@Immutable
data class UpdateOffer(
    val version: String,
    val tag: String,
    val releaseUrl: String,
    val apkAsset: UpdateAsset?
)

@Immutable
sealed class UpdateUiState {
    data object Idle : UpdateUiState()
    data object Checking : UpdateUiState()
    data class UpToDate(val currentVersion: String) : UpdateUiState()
    data class Available(val offer: UpdateOffer) : UpdateUiState()
    data class DownloadEnqueued(val version: String, val viaBrowser: Boolean) : UpdateUiState()
    data class Error(val message: String) : UpdateUiState()
}

object UpdateChecker {
    const val LATEST_MANIFEST_URL =
        "https://github.com/esconer/audioshare-ultra/releases/latest/download/latest.json"
    const val PINNED_RELEASE_PREFIX =
        "https://github.com/esconer/audioshare-ultra/releases/"
    const val CHECK_INTERVAL_MS = 86_400_000L // 24 hours

    private const val CONNECT_TIMEOUT_MS = 10_000
    private const val READ_TIMEOUT_MS = 10_000
    private const val MAX_MANIFEST_BYTES = 65_536 // 64 KiB
    private const val APK_MIME_TYPE = "application/vnd.android.package-archive"
    private const val DOWNLOADS_PROVIDER_PACKAGE = "com.android.providers.downloads"

    /**
     * Validates that [url] strictly uses the pinned GitHub Releases HTTPS prefix
     * and contains no path traversal (`..`), whitespace, or control characters.
     */
    fun isPinnedReleaseUrl(url: String): Boolean {
        if (!url.startsWith(PINNED_RELEASE_PREFIX)) return false
        if (url.contains("..")) return false
        if (url.contains('\\')) return false
        for (ch in url) {
            if (ch.isWhitespace() || ch.code < 0x21 || ch.code == 0x7F) {
                return false
            }
        }
        return true
    }

    private data class SemVer(
        val major: Int,
        val minor: Int,
        val patch: Int,
        val prerelease: List<String>
    )

    private val SEMVER_IDENT_REGEX = Regex("^[0-9A-Za-z-]+$")
    private val SEMVER_DIGITS_REGEX = Regex("^[0-9]+$")

    /**
     * Parses `MAJOR.MINOR.PATCH[-prerelease][+build]` strictly per SemVer 2.0.0
     * after stripping an optional single leading `v`/`V`. Returns `null` if invalid.
     */
    private fun parseSemver(raw: String): SemVer? {
        val trimmed = raw.trim()
        val withoutPrefix = if (trimmed.startsWith('v') || trimmed.startsWith('V')) {
            trimmed.substring(1)
        } else {
            trimmed
        }
        if (withoutPrefix.isEmpty()) return null

        val plusIdx = withoutPrefix.indexOf('+')
        val beforeBuild = if (plusIdx >= 0) {
            val buildMeta = withoutPrefix.substring(plusIdx + 1)
            if (buildMeta.isEmpty()) return null
            val buildParts = buildMeta.split('.')
            if (buildParts.any { it.isEmpty() || !SEMVER_IDENT_REGEX.matches(it) }) return null
            withoutPrefix.substring(0, plusIdx)
        } else {
            withoutPrefix
        }

        val dashIdx = beforeBuild.indexOf('-')
        val core = if (dashIdx >= 0) beforeBuild.substring(0, dashIdx) else beforeBuild
        val prerelease = if (dashIdx >= 0) {
            val preRaw = beforeBuild.substring(dashIdx + 1)
            if (preRaw.isEmpty()) return null
            val preParts = preRaw.split('.')
            if (preParts.any { part ->
                    part.isEmpty() ||
                        !SEMVER_IDENT_REGEX.matches(part) ||
                        (SEMVER_DIGITS_REGEX.matches(part) && part.length > 1 && part.startsWith('0'))
                }
            ) {
                return null
            }
            preParts
        } else {
            emptyList()
        }

        val parts = core.split('.')
        if (parts.size != 3) return null
        if (parts.any { !SEMVER_DIGITS_REGEX.matches(it) || (it.length > 1 && it.startsWith('0')) }) {
            return null
        }
        val major = parts[0].toIntOrNull() ?: return null
        val minor = parts[1].toIntOrNull() ?: return null
        val patch = parts[2].toIntOrNull() ?: return null
        if (major < 0 || minor < 0 || patch < 0) return null
        return SemVer(major, minor, patch, prerelease)
    }

    private fun compareNumericStrings(a: String, b: String): Int {
        val na = a.trimStart('0').ifEmpty { "0" }
        val nb = b.trimStart('0').ifEmpty { "0" }
        if (na.length != nb.length) return na.length.compareTo(nb.length)
        return na.compareTo(nb)
    }

    private fun compareSemver(a: SemVer, b: SemVer): Int {
        if (a.major != b.major) return a.major.compareTo(b.major)
        if (a.minor != b.minor) return a.minor.compareTo(b.minor)
        if (a.patch != b.patch) return a.patch.compareTo(b.patch)

        val aHasPre = a.prerelease.isNotEmpty()
        val bHasPre = b.prerelease.isNotEmpty()
        if (!aHasPre && !bHasPre) return 0
        if (aHasPre && !bHasPre) return -1
        if (!aHasPre && bHasPre) return 1

        val count = minOf(a.prerelease.size, b.prerelease.size)
        for (i in 0 until count) {
            val ai = a.prerelease[i]
            val bi = b.prerelease[i]
            if (ai == bi) continue
            val aNum = SEMVER_DIGITS_REGEX.matches(ai)
            val bNum = SEMVER_DIGITS_REGEX.matches(bi)
            return when {
                aNum && bNum -> compareNumericStrings(ai, bi)
                aNum -> -1
                bNum -> 1
                else -> ai.compareTo(bi)
            }
        }
        return a.prerelease.size.compareTo(b.prerelease.size)
    }

    /**
     * Returns `true` strictly when [remote] is a valid semver newer than [local].
     */
    fun isNewerVersion(remote: String, local: String): Boolean {
        val r = parseSemver(remote) ?: return false
        val l = parseSemver(local) ?: return false
        return compareSemver(r, l) > 0
    }

    /**
     * Reads the installed app version name via [PackageManager.getPackageInfo]
     * (never `BuildConfig.VERSION_NAME`, as `buildFeatures.buildConfig` is disabled).
     */
    fun getInstalledVersionName(context: Context): String = runCatching {
        val info = if (Build.VERSION.SDK_INT >= Build.VERSION_CODES.TIRAMISU) {
            context.packageManager.getPackageInfo(
                context.packageName,
                PackageManager.PackageInfoFlags.of(0)
            )
        } else {
            @Suppress("DEPRECATION")
            context.packageManager.getPackageInfo(context.packageName, 0)
        }
        info.versionName?.trim()?.takeIf { it.isNotEmpty() } ?: "0.0.0"
    }.getOrDefault("0.0.0")

    /**
     * Blocking HTTPS fetch of [LATEST_MANIFEST_URL]. Call only from a background thread.
     */
    fun fetchLatestUpdate(currentVersion: String): UpdateUiState {
        var conn: HttpURLConnection? = null
        return try {
            val url = URL(LATEST_MANIFEST_URL)
            if (!url.protocol.equals("https", ignoreCase = true)) {
                return UpdateUiState.Error("Blocked non-HTTPS update URL.")
            }
            conn = (url.openConnection() as? HttpURLConnection)
                ?: return UpdateUiState.Error("Unable to open HTTPS connection.")
            conn.apply {
                requestMethod = "GET"
                connectTimeout = CONNECT_TIMEOUT_MS
                readTimeout = READ_TIMEOUT_MS
                instanceFollowRedirects = true
                useCaches = false
                setRequestProperty("Accept", "application/json")
                setRequestProperty("User-Agent", "AudioShare-Ultra-Android/$currentVersion")
            }

            val code = conn.responseCode
            if (code !in 200..299) {
                return UpdateUiState.Error("Update check failed (HTTP $code).")
            }

            // Ensure any HTTP redirect stayed on HTTPS.
            val finalUrl = conn.url?.toString().orEmpty()
            if (!finalUrl.startsWith("https://", ignoreCase = true)) {
                return UpdateUiState.Error("Blocked non-HTTPS redirect during update check.")
            }

            val body = conn.inputStream.use { input ->
                val buffer = ByteArray(4096)
                val out = ByteArrayOutputStream()
                var total = 0
                while (true) {
                    val read = input.read(buffer)
                    if (read == -1) break
                    total += read
                    if (total > MAX_MANIFEST_BYTES) {
                        throw IOException("Update manifest exceeds 64 KiB limit.")
                    }
                    out.write(buffer, 0, read)
                }
                String(out.toByteArray(), StandardCharsets.UTF_8)
            }

            val json = JSONObject(body)
            val rawSchema = json.opt("schema_version")
            val schemaVersion = (rawSchema as? Int)?.toLong() ?: (rawSchema as? Long)
            if (schemaVersion != 1L) {
                return UpdateUiState.Error("Unsupported update manifest schema.")
            }
            val version = json.optNonNullString("version")
            if (version.isEmpty()) {
                return UpdateUiState.Error("Update manifest is missing version.")
            }
            val tag = json.optNonNullString("tag").ifEmpty { "v$version" }
            val releaseUrl = json.optNonNullString("release_url")
            if (!isPinnedReleaseUrl(releaseUrl)) {
                return UpdateUiState.Error("Update manifest release URL failed pinning check.")
            }

            val apkAsset = json.optJSONObject("assets")?.optJSONObject("android_apk")?.let { obj ->
                val assetUrl = obj.optNonNullString("url")
                if (!isPinnedReleaseUrl(assetUrl)) {
                    null
                } else {
                    val rawName = obj.optNonNullString("name")
                        .ifEmpty { "AudioShareUltra-v$version.apk" }
                    UpdateAsset(
                        name = rawName,
                        url = assetUrl,
                        sha256 = obj.optNonNullString("sha256"),
                        size = obj.optLong("size", 0L).coerceAtLeast(0L)
                    )
                }
            }

            if (isNewerVersion(version, currentVersion)) {
                UpdateUiState.Available(
                    UpdateOffer(
                        version = version,
                        tag = tag,
                        releaseUrl = releaseUrl,
                        apkAsset = apkAsset
                    )
                )
            } else {
                UpdateUiState.UpToDate(currentVersion = currentVersion)
            }
        } catch (e: IOException) {
            UpdateUiState.Error(e.message?.takeIf { it.isNotBlank() } ?: "Network error while checking for updates.")
        } catch (e: Exception) {
            UpdateUiState.Error(e.message?.takeIf { it.isNotBlank() } ?: "Failed to parse update manifest.")
        } finally {
            conn?.disconnect()
        }
    }

    private fun sanitizeFilename(rawName: String, version: String): String {
        val base = rawName.substringAfterLast('/').substringAfterLast('\\')
            .replace(Regex("[^A-Za-z0-9._-]"), "_")
            .trim('_')
        val candidate = if (base.isBlank() || base == "." || base == "..") {
            "AudioShareUltra-v${version.replace(Regex("[^A-Za-z0-9._-]"), "_")}.apk"
        } else {
            base
        }
        return if (candidate.endsWith(".apk", ignoreCase = true)) candidate else "$candidate.apk"
    }

    private fun isDownloadManagerEnabled(context: Context): Boolean = runCatching {
        val state = context.packageManager.getApplicationEnabledSetting(DOWNLOADS_PROVIDER_PACKAGE)
        state != PackageManager.COMPONENT_ENABLED_STATE_DISABLED &&
            state != PackageManager.COMPONENT_ENABLED_STATE_DISABLED_USER &&
            state != PackageManager.COMPONENT_ENABLED_STATE_DISABLED_UNTIL_USED
    }.getOrDefault(true)

    private fun openInBrowser(context: Context, url: String): Result<Boolean> {
        if (!isPinnedReleaseUrl(url)) {
            return Result.failure(IllegalArgumentException("Release URL failed pinning check."))
        }
        return try {
            val intent = Intent(Intent.ACTION_VIEW, Uri.parse(url)).apply {
                addFlags(Intent.FLAG_ACTIVITY_NEW_TASK)
            }
            context.startActivity(intent)
            Result.success(true)
        } catch (e: ActivityNotFoundException) {
            Result.failure(e)
        } catch (e: SecurityException) {
            Result.failure(e)
        }
    }

    /**
     * Enqueues the verified pinned APK download via [DownloadManager] on API 29+
     * with zero storage permissions, or falls back to opening the pinned URL in
     * the system browser (`ACTION_VIEW`) on API 26–28 or when DownloadManager is
     * unavailable/disabled.
     *
     * Returns `Result.success(false)` when queued in [DownloadManager], and
     * `Result.success(true)` when opened in the browser.
     */
    fun enqueueApkDownload(context: Context, offer: UpdateOffer): Result<Boolean> {
        val validApk = offer.apkAsset?.takeIf { isPinnedReleaseUrl(it.url) }
        val fallbackUrl = validApk?.url ?: offer.releaseUrl
        if (!isPinnedReleaseUrl(fallbackUrl)) {
            return Result.failure(IllegalArgumentException("Update URL failed pinning check."))
        }

        if (Build.VERSION.SDK_INT >= Build.VERSION_CODES.Q && validApk != null && isDownloadManagerEnabled(context)) {
            val dm = context.getSystemService(Context.DOWNLOAD_SERVICE) as? DownloadManager
            if (dm != null) {
                try {
                    val fileName = sanitizeFilename(validApk.name, offer.version)
                    val request = DownloadManager.Request(Uri.parse(validApk.url)).apply {
                        setTitle("AudioShare Ultra v${offer.version}")
                        setDescription("Tap notification when finished to install")
                        setNotificationVisibility(
                            DownloadManager.Request.VISIBILITY_VISIBLE_NOTIFY_COMPLETED
                        )
                        setMimeType(APK_MIME_TYPE)
                        setDestinationInExternalPublicDir(Environment.DIRECTORY_DOWNLOADS, fileName)
                        setAllowedOverMetered(true)
                        setAllowedOverRoaming(false)
                    }
                    val downloadId = dm.enqueue(request)
                    if (downloadId >= 0L) {
                        return Result.success(false)
                    }
                } catch (_: SecurityException) {
                    // Fall back to browser below.
                } catch (_: IllegalArgumentException) {
                    // Fall back to browser below.
                } catch (_: IllegalStateException) {
                    // Fall back to browser below.
                }
            }
        }

        return openInBrowser(context, fallbackUrl)
    }

    /** Reads a JSON string without org.json's quirk of coercing JSON null to "null". */
    private fun JSONObject.optNonNullString(key: String): String {
        if (isNull(key)) return ""
        return (opt(key) as? String)?.trim() ?: ""
    }
}
