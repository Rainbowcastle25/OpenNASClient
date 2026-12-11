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
import javax.crypto.Cipher
import javax.crypto.KeyGenerator
import javax.crypto.SecretKey
import javax.crypto.spec.GCMParameterSpec

internal class SecretStore(context: Context) {
    private val preferences by lazy { context.getSharedPreferences(PREFERENCES, Context.MODE_PRIVATE) }

    fun get(key: String): String? {
        val associatedData = key.toByteArray(Charsets.UTF_8)
        val entry = preferences.getString(preferenceKey(associatedData), null) ?: return null
        val (encodedIv, encodedCiphertext) = entry.split(':', limit = 2)
        val iv = Base64.decode(encodedIv, Base64.NO_WRAP)
        val encrypted = Base64.decode(encodedCiphertext, Base64.NO_WRAP)
        val secretKey = checkNotNull(existingKey())
        val cipher = Cipher.getInstance(CIPHER)
        cipher.init(Cipher.DECRYPT_MODE, secretKey, GCMParameterSpec(128, iv))
        cipher.updateAAD(associatedData)
        val cleartext = cipher.doFinal(encrypted)
        return try {
            cleartext.toString(Charsets.UTF_8)
        } finally {
            cleartext.fill(0)
        }
    }

    fun set(key: String, value: String) {
        val associatedData = key.toByteArray(Charsets.UTF_8)
        val secretKey = existingKey() ?: run {
            // Existing ciphertext with a missing alias must remain available for
            // explicit removal, and must never be replaced with a new key silently.
            check(preferences.all.isEmpty())
            generateKey()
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
        check(preferences.edit().putString(preferenceKey(associatedData), "$iv:$ciphertext").commit())
    }

    fun delete(key: String) {
        val name = preferenceKey(key.toByteArray(Charsets.UTF_8))
        check(preferences.edit().remove(name).commit())
    }

    private fun preferenceKey(associatedData: ByteArray): String =
        MessageDigest.getInstance("SHA-256").digest(associatedData)
            .joinToString("") { "%02x".format(it) }

    private fun existingKey(): SecretKey? {
        val store = KeyStore.getInstance(KEYSTORE).apply { load(null) }
        return store.getKey(ALIAS, null) as SecretKey?
    }

    private fun generateKey(): SecretKey {
        if (Build.VERSION.SDK_INT >= Build.VERSION_CODES.P) {
            tryGenerateStrongBoxKey()?.let { return it }
        }
        return generateKey(keySpec().build())
    }

    @TargetApi(Build.VERSION_CODES.P)
    private fun tryGenerateStrongBoxKey(): SecretKey? = try {
        generateKey(keySpec().setIsStrongBoxBacked(true).build())
    } catch (_: StrongBoxUnavailableException) {
        null
    }

    private fun keySpec(): KeyGenParameterSpec.Builder =
        KeyGenParameterSpec.Builder(ALIAS, KeyProperties.PURPOSE_ENCRYPT or KeyProperties.PURPOSE_DECRYPT)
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
        const val ALIAS = "opennas.secrets.v1"
        const val KEYSTORE = "AndroidKeyStore"
        const val CIPHER = "AES/GCM/NoPadding"
    }
}
