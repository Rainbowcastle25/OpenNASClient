package org.opennas.android

import android.annotation.TargetApi
import android.content.Context
import android.os.Build
import android.security.keystore.KeyGenParameterSpec
import android.security.keystore.KeyProperties
import android.security.keystore.StrongBoxUnavailableException
import android.util.Base64
import java.security.KeyStore
import java.security.MessageDigest
import java.util.UUID
import javax.crypto.Cipher
import javax.crypto.KeyGenerator
import javax.crypto.SecretKey
import javax.crypto.spec.GCMParameterSpec

internal class SecretStore(context: Context) {
    private val preferences by lazy { context.getSharedPreferences(PREFERENCES, Context.MODE_PRIVATE) }

    // Each entry records the Keystore alias that encrypted it. A missing alias is
    // never treated as proof of key loss: Android 11 can return null from
    // getKey() while the Keystore service restarts. So nothing is ever wiped and
    // no key is generated under an alias that might still exist. Writes after a
    // missing alias go to a fresh, uniquely named alias instead.
    fun get(key: String): String? {
        val associatedData = key.toByteArray(Charsets.UTF_8)
        val entry = preferences.getString(preferenceKey(associatedData), null) ?: return null
        val parts = entry.split(':')
        val (alias, encodedIv, encodedCiphertext) = when (parts.size) {
            2 -> Triple(LEGACY_ALIAS, parts[0], parts[1])
            3 -> Triple(parts[0], parts[1], parts[2])
            else -> throw IllegalStateException()
        }
        require(alias.startsWith(ALIAS_PREFIX))
        // Unavailable, not absent: the caller reports an error and may retry.
        val secretKey = checkNotNull(existingKey(alias))
        val cipher = Cipher.getInstance(CIPHER)
        cipher.init(Cipher.DECRYPT_MODE, secretKey, GCMParameterSpec(128, Base64.decode(encodedIv, Base64.NO_WRAP)))
        cipher.updateAAD(associatedData)
        val cleartext = cipher.doFinal(Base64.decode(encodedCiphertext, Base64.NO_WRAP))
        return try {
            cleartext.toString(Charsets.UTF_8)
        } finally {
            cleartext.fill(0)
        }
    }

    fun set(key: String, value: String) {
        val associatedData = key.toByteArray(Charsets.UTF_8)
        val current = preferences.getString(CURRENT_ALIAS, LEGACY_ALIAS) ?: LEGACY_ALIAS
        val (alias, secretKey) = existingKey(current)?.let { current to it } ?: run {
            val fresh = ALIAS_PREFIX + UUID.randomUUID().toString().replace("-", "")
            val generated = generateKey(fresh)
            check(preferences.edit().putString(CURRENT_ALIAS, fresh).commit())
            fresh to generated
        }
        val cipher = Cipher.getInstance(CIPHER)
        cipher.init(Cipher.ENCRYPT_MODE, secretKey)
        cipher.updateAAD(associatedData)
        val cleartext = value.toByteArray(Charsets.UTF_8)
        val encrypted = try {
            cipher.doFinal(cleartext)
        } finally {
            cleartext.fill(0)
        }
        val iv = Base64.encodeToString(cipher.iv, Base64.NO_WRAP)
        val ciphertext = Base64.encodeToString(encrypted, Base64.NO_WRAP)
        check(preferences.edit().putString(preferenceKey(associatedData), "$alias:$iv:$ciphertext").commit())
    }

    fun delete(key: String) {
        val name = preferenceKey(key.toByteArray(Charsets.UTF_8))
        check(preferences.edit().remove(name).commit())
    }

    private fun preferenceKey(associatedData: ByteArray): String =
        MessageDigest.getInstance("SHA-256").digest(associatedData)
            .joinToString("") { "%02x".format(it) }

    private fun existingKey(alias: String): SecretKey? {
        val store = KeyStore.getInstance(KEYSTORE).apply { load(null) }
        return store.getKey(alias, null) as SecretKey?
    }

    private fun generateKey(alias: String): SecretKey {
        if (Build.VERSION.SDK_INT >= Build.VERSION_CODES.P) {
            tryGenerateStrongBoxKey(alias)?.let { return it }
        }
        return generateKey(keySpec(alias).build())
    }

    @TargetApi(Build.VERSION_CODES.P)
    private fun tryGenerateStrongBoxKey(alias: String): SecretKey? = try {
        generateKey(keySpec(alias).setIsStrongBoxBacked(true).build())
    } catch (_: StrongBoxUnavailableException) {
        null
    }

    private fun keySpec(alias: String): KeyGenParameterSpec.Builder =
        KeyGenParameterSpec.Builder(alias, KeyProperties.PURPOSE_ENCRYPT or KeyProperties.PURPOSE_DECRYPT)
            .setKeySize(256)
            .setBlockModes(KeyProperties.BLOCK_MODE_GCM)
            .setEncryptionPaddings(KeyProperties.ENCRYPTION_PADDING_NONE)
            .setRandomizedEncryptionRequired(true)

    private fun generateKey(spec: KeyGenParameterSpec): SecretKey =
        KeyGenerator.getInstance(KeyProperties.KEY_ALGORITHM_AES, KEYSTORE).run {
            init(spec)
            generateKey()
        }

    private companion object {
        const val PREFERENCES = "opennas_secrets"
        const val ALIAS_PREFIX = "opennas.secrets."
        const val LEGACY_ALIAS = "opennas.secrets.v1"
        // Not a SHA-256 hex name, so it can't collide with an entry key.
        const val CURRENT_ALIAS = "current_alias"
        const val KEYSTORE = "AndroidKeyStore"
        const val CIPHER = "AES/GCM/NoPadding"
    }
}
