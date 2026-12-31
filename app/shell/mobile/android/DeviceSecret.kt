package io.github.orion2809.nacre

import android.app.Activity
import android.content.Context
import android.os.Build
import android.security.keystore.KeyGenParameterSpec
import android.security.keystore.KeyProperties
import android.util.Base64
import app.tauri.annotation.Command
import app.tauri.annotation.InvokeArg
import app.tauri.annotation.TauriPlugin
import app.tauri.plugin.Invoke
import app.tauri.plugin.JSObject
import app.tauri.plugin.Plugin
import java.security.KeyStore
import java.security.ProviderException
import javax.crypto.Cipher
import javax.crypto.KeyGenerator
import javax.crypto.SecretKey
import javax.crypto.spec.GCMParameterSpec

@InvokeArg
class StoreArgs {
    lateinit var secret: String
}

/** Keeps the device secret in a file that only this device's Keystore can open. */
@TauriPlugin
class DeviceSecret(private val activity: Activity) : Plugin(activity) {
    private val file get() = activity.getSharedPreferences("device-secret", Context.MODE_PRIVATE)

    private fun known() = KeyStore.getInstance("AndroidKeyStore").apply { load(null) }.getKey(NAME, null) as? SecretKey

    private fun key(): SecretKey {
        known()?.let { return it }
        return try {
            create(strongBox = Build.VERSION.SDK_INT >= Build.VERSION_CODES.P)
            // Some phones have such a chip, and it can't make the key.
        } catch (_: ProviderException) {
            create(strongBox = false)
        }
    }

    private fun create(strongBox: Boolean): SecretKey {
        val spec = KeyGenParameterSpec.Builder(NAME, KeyProperties.PURPOSE_ENCRYPT or KeyProperties.PURPOSE_DECRYPT)
            .setBlockModes(KeyProperties.BLOCK_MODE_GCM)
            .setEncryptionPaddings(KeyProperties.ENCRYPTION_PADDING_NONE)
            .setKeySize(256)
        if (strongBox && Build.VERSION.SDK_INT >= Build.VERSION_CODES.P) spec.setIsStrongBoxBacked(true)
        return KeyGenerator.getInstance(KeyProperties.KEY_ALGORITHM_AES, "AndroidKeyStore").run {
            init(spec.build())
            generateKey()
        }
    }

    @Command
    fun load(invoke: Invoke) {
        try {
            val answer = JSObject()
            file.getString("wrapped", null)?.let { wrapped ->
                val (iv, box) = wrapped.split('.').map { Base64.decode(it, Base64.NO_WRAP) }
                val cipher = Cipher.getInstance(MODE)
                // A new key opens nothing.
                val key = known() ?: return invoke.reject("KeyGone")
                cipher.init(Cipher.DECRYPT_MODE, key, GCMParameterSpec(128, iv))
                answer.put("secret", Base64.encodeToString(cipher.doFinal(box), Base64.NO_WRAP))
            }
            invoke.resolve(answer)
        } catch (error: Exception) {
            invoke.reject(error.javaClass.simpleName)
        }
    }

    @Command
    fun store(invoke: Invoke) {
        try {
            val secret = Base64.decode(invoke.parseArgs(StoreArgs::class.java).secret, Base64.NO_WRAP)
            val cipher = Cipher.getInstance(MODE)
            cipher.init(Cipher.ENCRYPT_MODE, key())
            val parts = listOf(cipher.iv, cipher.doFinal(secret)).joinToString(".") { Base64.encodeToString(it, Base64.NO_WRAP) }
            check(file.edit().putString("wrapped", parts).commit())
            invoke.resolve(JSObject())
        } catch (error: Exception) {
            invoke.reject(error.javaClass.simpleName)
        }
    }

    private companion object {
        const val NAME = "nacre-device-secret"
        const val MODE = "AES/GCM/NoPadding"
    }
}
