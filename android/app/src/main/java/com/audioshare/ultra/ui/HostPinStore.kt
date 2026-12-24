package com.audioshare.ultra.ui

import android.content.SharedPreferences
import android.security.keystore.KeyGenParameterSpec
import android.security.keystore.KeyPermanentlyInvalidatedException
import android.security.keystore.KeyProperties
import android.util.Base64
import android.util.Log
import java.io.IOException
import java.security.GeneralSecurityException
import java.security.KeyStore
import java.security.ProviderException
import java.security.UnrecoverableKeyException
import javax.crypto.AEADBadTagException
import javax.crypto.Cipher
import javax.crypto.KeyGenerator
import javax.crypto.SecretKey
import javax.crypto.spec.GCMParameterSpec

/**
 * Per-host PIN persistence backed by `SharedPreferences` with Android Keystore
 * AES-256-GCM encryption (`enc_v1:<base64(iv + ciphertext)>`).
 *
 * Switching between multiple PCs (for example Linux <-> Windows) keeps each
 * host's pairing PIN isolated under `host_pin_v1_<host>`, while transparently
 * migrating any legacy global `pin_code` or plaintext `host_pin_v1_*` entries
 * into Keystore-encrypted form on read/migrate. If a broken OEM Keystore throws
 * `GeneralSecurityException` (or `ProviderException`), operations degrade
 * safely without crashing.
 */
internal object HostPinStore {
    private const val TAG = "HostPinStore"
    private const val PREFIX = "host_pin_v1_"
    private const val LEGACY_KEY = "pin_code"
    private const val LAST_HOST_KEY = "last_host_addr"

    private const val KEYSTORE_PROVIDER = "AndroidKeyStore"
    private const val KEY_ALIAS = "audioshare_ultra_host_pin_v1"
    private const val TRANSFORMATION = "AES/GCM/NoPadding"
    private const val ENC_PREFIX = "enc_v1:"
    private const val GCM_IV_LENGTH_BYTES = 12
    private const val GCM_TAG_LENGTH_BITS = 128
    private const val GCM_TAG_LENGTH_BYTES = GCM_TAG_LENGTH_BITS / 8

    private val keystoreLock = Any()

    @Volatile
    private var legacyHostPinsMigrated: Boolean = false

    private const val KEYSTORE_BACKOFF_NS = 60_000_000_000L // 60 s transient cooldown

    @Volatile
    private var keystoreBackoffUntilNanos: Long = 0L

    private fun isKeystoreInBackoff(): Boolean {
        val until = keystoreBackoffUntilNanos
        return until != 0L && System.nanoTime() - until < 0L
    }

    private fun markKeystoreBackoff() {
        val until = System.nanoTime() + KEYSTORE_BACKOFF_NS
        keystoreBackoffUntilNanos = if (until == 0L) 1L else until
    }

    private sealed interface DecryptResult {
        data class Success(
            val value: String,
            val wasLegacyPlaintext: Boolean
        ) : DecryptResult

        data object Corrupted : DecryptResult
        data object TransientError : DecryptResult
    }

    internal fun normalizeHost(host: String): String {
        val raw = host.trim().lowercase()
        if (raw.isEmpty()) return ""
        if (raw.startsWith("[")) {
            val closeIdx = raw.indexOf(']')
            if (closeIdx < 0) return raw
            val hostPart = raw.substring(0, closeIdx + 1)
            val afterBracket = raw.substring(closeIdx + 1)
            val port = if (afterBracket.startsWith(":")) afterBracket.substring(1).trim() else ""
            return if (port.isNotEmpty()) "$hostPart:$port" else "$hostPart:65530"
        }
        val colonCount = raw.count { it == ':' }
        return when {
            colonCount == 0 -> "$raw:65530"
            colonCount == 1 -> {
                val base = raw.substringBefore(':').trim()
                val port = raw.substringAfter(':').trim()
                if (base.isEmpty()) "" else if (port.isNotEmpty()) "$base:$port" else "$base:65530"
            }
            else -> "[$raw]:65530"
        }
    }

    private fun keyFor(host: String): String = PREFIX + normalizeHost(host)

    @Throws(GeneralSecurityException::class, IOException::class)
    private fun getOrCreateSecretKey(): SecretKey {
        val keyStore = KeyStore.getInstance(KEYSTORE_PROVIDER).apply { load(null) }
        val existing = keyStore.getKey(KEY_ALIAS, null) as? SecretKey
        if (existing != null) return existing

        val keyGenerator = KeyGenerator.getInstance(KeyProperties.KEY_ALGORITHM_AES, KEYSTORE_PROVIDER)
        val spec = KeyGenParameterSpec.Builder(
            KEY_ALIAS,
            KeyProperties.PURPOSE_ENCRYPT or KeyProperties.PURPOSE_DECRYPT
        )
            .setBlockModes(KeyProperties.BLOCK_MODE_GCM)
            .setEncryptionPaddings(KeyProperties.ENCRYPTION_PADDING_NONE)
            .setKeySize(256)
            .setRandomizedEncryptionRequired(true)
            .build()
        keyGenerator.init(spec)
        return keyGenerator.generateKey()
    }

    private fun deleteSecretKeyLocked() {
        runCatching {
            val keyStore = KeyStore.getInstance(KEYSTORE_PROVIDER).apply { load(null) }
            if (keyStore.containsAlias(KEY_ALIAS)) {
                keyStore.deleteEntry(KEY_ALIAS)
            }
        }
    }

    @Throws(GeneralSecurityException::class, IOException::class)
    private fun encryptOnceLocked(plaintext: String): String {
        val key = getOrCreateSecretKey()
        val cipher = Cipher.getInstance(TRANSFORMATION)
        cipher.init(Cipher.ENCRYPT_MODE, key)
        val iv = cipher.iv
        if (iv == null || iv.size != GCM_IV_LENGTH_BYTES) {
            throw GeneralSecurityException("Unexpected AES/GCM IV length: ${iv?.size ?: 0}")
        }
        val ciphertext = cipher.doFinal(plaintext.toByteArray(Charsets.UTF_8))
        val combined = ByteArray(iv.size + ciphertext.size)
        System.arraycopy(iv, 0, combined, 0, iv.size)
        System.arraycopy(ciphertext, 0, combined, iv.size, ciphertext.size)
        return ENC_PREFIX + Base64.encodeToString(combined, Base64.NO_WRAP)
    }

    private fun encryptForStorage(plaintext: String): String {
        if (isKeystoreInBackoff()) return plaintext
        return synchronized(keystoreLock) {
            if (isKeystoreInBackoff()) return@synchronized plaintext
            try {
                encryptOnceLocked(plaintext).also { keystoreBackoffUntilNanos = 0L }
            } catch (e: KeyPermanentlyInvalidatedException) {
                Log.w(TAG, "Keystore key permanently invalidated; regenerating key and retrying once", e)
                deleteSecretKeyLocked()
                try {
                    encryptOnceLocked(plaintext).also { keystoreBackoffUntilNanos = 0L }
                } catch (retryErr: Exception) {
                    markKeystoreBackoff()
                    Log.w(TAG, "Keystore encryption retry failed; temporarily falling back to plaintext storage", retryErr)
                    plaintext
                }
            } catch (e: UnrecoverableKeyException) {
                Log.w(TAG, "Keystore key unrecoverable; regenerating key and retrying once", e)
                deleteSecretKeyLocked()
                try {
                    encryptOnceLocked(plaintext).also { keystoreBackoffUntilNanos = 0L }
                } catch (retryErr: Exception) {
                    markKeystoreBackoff()
                    Log.w(TAG, "Keystore encryption retry failed; temporarily falling back to plaintext storage", retryErr)
                    plaintext
                }
            } catch (e: ProviderException) {
                markKeystoreBackoff()
                Log.w(TAG, "OEM Keystore provider error; preserving existing key and backing off encryption", e)
                plaintext
            } catch (e: GeneralSecurityException) {
                markKeystoreBackoff()
                Log.w(TAG, "Keystore security error; preserving existing key and backing off encryption", e)
                plaintext
            } catch (e: IOException) {
                markKeystoreBackoff()
                Log.w(TAG, "Keystore I/O error during encryption; preserving existing key and backing off encryption", e)
                plaintext
            }
        }
    }

    private fun decryptFromStorage(stored: String): DecryptResult {
        if (!stored.startsWith(ENC_PREFIX)) {
            return DecryptResult.Success(value = stored, wasLegacyPlaintext = true)
        }
        return synchronized(keystoreLock) {
            try {
                val encoded = stored.substring(ENC_PREFIX.length)
                val combined = Base64.decode(encoded, Base64.NO_WRAP)
                if (combined.size < GCM_IV_LENGTH_BYTES + GCM_TAG_LENGTH_BYTES) {
                    Log.w(TAG, "Encrypted host PIN payload truncated; marking corrupted")
                    return@synchronized DecryptResult.Corrupted
                }
                val iv = combined.copyOfRange(0, GCM_IV_LENGTH_BYTES)
                val ciphertext = combined.copyOfRange(GCM_IV_LENGTH_BYTES, combined.size)
                val key = getOrCreateSecretKey()
                val cipher = Cipher.getInstance(TRANSFORMATION)
                cipher.init(Cipher.DECRYPT_MODE, key, GCMParameterSpec(GCM_TAG_LENGTH_BITS, iv))
                val plainBytes = cipher.doFinal(ciphertext)
                DecryptResult.Success(
                    value = String(plainBytes, Charsets.UTF_8),
                    wasLegacyPlaintext = false
                )
            } catch (e: AEADBadTagException) {
                Log.w(TAG, "Ciphertext authentication tag mismatch for stored host PIN; marking corrupted", e)
                DecryptResult.Corrupted
            } catch (e: IllegalArgumentException) {
                Log.w(TAG, "Malformed base64/IV payload in stored host PIN; marking corrupted", e)
                DecryptResult.Corrupted
            } catch (e: GeneralSecurityException) {
                Log.w(TAG, "Keystore decryption failed for stored host PIN; preserving stored entry", e)
                DecryptResult.TransientError
            } catch (e: ProviderException) {
                Log.w(TAG, "OEM Keystore provider error during decryption; preserving stored entry", e)
                DecryptResult.TransientError
            } catch (e: IOException) {
                Log.w(TAG, "Keystore I/O error during decryption; preserving stored entry", e)
                DecryptResult.TransientError
            }
        }
    }

    /**
     * Migrates any legacy global `pin_code` once into `host_pin_v1_<last_host_addr>`
     * (encrypted) and deletes `LEGACY_KEY` so it can never leak onto another host,
     * and transparently re-encrypts any legacy plaintext `host_pin_v1_*` entries.
     */
    private fun migrateLegacyPinIfNeeded(prefs: SharedPreferences) {
        if (prefs.contains(LEGACY_KEY)) {
            val legacyPin = (prefs.getString(LEGACY_KEY, "") ?: "").trim()
            val lastHost = normalizeHost(prefs.getString(LAST_HOST_KEY, "") ?: "")
            prefs.edit().apply {
                if (lastHost.isNotEmpty() && legacyPin.isNotEmpty()) {
                    val targetKey = keyFor(lastHost)
                    if (!prefs.contains(targetKey)) {
                        putString(targetKey, encryptForStorage(legacyPin))
                    }
                }
                remove(LEGACY_KEY)
            }.apply()
        }

        if (legacyHostPinsMigrated) return
        val pendingPlaintext = prefs.all.entries.filter { (key, value) ->
            key.startsWith(PREFIX) && value is String && !value.startsWith(ENC_PREFIX)
        }
        if (pendingPlaintext.isEmpty()) {
            legacyHostPinsMigrated = true
            return
        }
        var hasUpdates = false
        val editor = prefs.edit()
        for ((key, value) in pendingPlaintext) {
            val plaintext = value as String
            val encrypted = encryptForStorage(plaintext)
            if (encrypted.startsWith(ENC_PREFIX)) {
                editor.putString(key, encrypted)
                hasUpdates = true
            } else {
                // Broken OEM Keystore fell back to plaintext; stop retrying bulk scan.
                break
            }
        }
        if (hasUpdates) {
            editor.apply()
        }
        legacyHostPinsMigrated = true
    }

    /**
     * Returns the saved PIN for [host], or `null` if no PIN has ever been
     * stored for this host (or if an encrypted entry cannot be decrypted).
     */
    fun getSavedPinForHost(prefs: SharedPreferences, host: String): String? {
        migrateLegacyPinIfNeeded(prefs)
        val normHost = normalizeHost(host)
        if (normHost.isEmpty()) return null
        val key = keyFor(normHost)
        val raw = prefs.getString(key, null) ?: return null
        return when (val decrypted = decryptFromStorage(raw)) {
            is DecryptResult.Corrupted -> {
                if (raw.startsWith(ENC_PREFIX)) {
                    prefs.edit().remove(key).apply()
                }
                null
            }
            is DecryptResult.TransientError -> null
            is DecryptResult.Success -> {
                if (decrypted.wasLegacyPlaintext && !isKeystoreInBackoff()) {
                    val encrypted = encryptForStorage(decrypted.value)
                    if (encrypted.startsWith(ENC_PREFIX)) {
                        prefs.edit().putString(key, encrypted).apply()
                    }
                }
                decrypted.value
            }
        }
    }

    /**
     * Returns the saved PIN for [host], or `""` when [host] is blank or has no
     * saved PIN.
     */
    fun getPin(prefs: SharedPreferences, host: String): String {
        migrateLegacyPinIfNeeded(prefs)
        val cleanHost = host.trim()
        if (cleanHost.isEmpty()) {
            return ""
        }
        return getSavedPinForHost(prefs, cleanHost) ?: ""
    }

    /**
     * Saves [pin] strictly under the encrypted per-host key for [host] without
     * touching the deprecated global `pin_code` key.
     */
    fun savePin(prefs: SharedPreferences, host: String, pin: String) {
        migrateLegacyPinIfNeeded(prefs)
        val normHost = normalizeHost(host)
        val cleanPin = pin.trim()
        if (normHost.isEmpty()) return
        prefs.edit().putString(keyFor(normHost), encryptForStorage(cleanPin)).apply()
    }
}
