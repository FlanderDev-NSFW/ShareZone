package dev.sharezone

import android.security.keystore.KeyGenParameterSpec
import android.security.keystore.KeyProperties
import uniffi.sharezone_ffi.SeedWrapper
import uniffi.sharezone_ffi.SzException
import java.security.KeyStore
import javax.crypto.Cipher
import javax.crypto.KeyGenerator
import javax.crypto.SecretKey
import javax.crypto.spec.GCMParameterSpec

/**
 * Keeps the device key seed encrypted at rest with an AES-256-GCM key held by the Android
 * Keystore (hardware-backed where available; the key never leaves it). Format: `iv[12] ‖ ct`.
 */
class KeystoreSeedWrapper : SeedWrapper {
    private val alias = "sharezone-device-seed"

    private fun key(): SecretKey {
        val ks = KeyStore.getInstance("AndroidKeyStore").apply { load(null) }
        (ks.getKey(alias, null) as? SecretKey)?.let { return it }
        val gen = KeyGenerator.getInstance(KeyProperties.KEY_ALGORITHM_AES, "AndroidKeyStore")
        gen.init(
            KeyGenParameterSpec.Builder(alias, KeyProperties.PURPOSE_ENCRYPT or KeyProperties.PURPOSE_DECRYPT)
                .setBlockModes(KeyProperties.BLOCK_MODE_GCM)
                .setEncryptionPaddings(KeyProperties.ENCRYPTION_PADDING_NONE)
                .setKeySize(256)
                .build(),
        )
        return gen.generateKey()
    }

    override fun wrap(plain: ByteArray): ByteArray = try {
        val c = Cipher.getInstance("AES/GCM/NoPadding")
        c.init(Cipher.ENCRYPT_MODE, key())
        c.iv + c.doFinal(plain)
    } catch (e: Exception) {
        throw SzException.Other("keystore wrap failed: ${e.javaClass.simpleName}")
    }

    override fun unwrap(wrapped: ByteArray): ByteArray = try {
        val c = Cipher.getInstance("AES/GCM/NoPadding")
        c.init(Cipher.DECRYPT_MODE, key(), GCMParameterSpec(128, wrapped, 0, 12))
        c.doFinal(wrapped, 12, wrapped.size - 12)
    } catch (e: Exception) {
        throw SzException.Other("keystore unwrap failed: ${e.javaClass.simpleName}")
    }
}
