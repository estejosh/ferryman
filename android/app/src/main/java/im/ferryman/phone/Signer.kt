package im.ferryman.phone

import android.content.Context
import android.os.Build
import android.security.keystore.KeyGenParameterSpec
import android.security.keystore.KeyProperties
import android.security.keystore.StrongBoxUnavailableException
import android.util.Base64
import org.json.JSONObject
import java.math.BigInteger
import java.security.KeyPairGenerator
import java.security.KeyStore
import java.security.PrivateKey
import java.security.Signature
import java.security.interfaces.ECPublicKey
import java.security.spec.ECGenParameterSpec
import javax.crypto.Cipher
import javax.crypto.KeyGenerator
import javax.crypto.SecretKey
import javax.crypto.spec.GCMParameterSpec

/**
 * This phone as a signer (ADR 0039). Three keys, made once on "Make this phone a signer":
 *
 * - `ferry-signer`: P-256 in Keystore (StrongBox where there is one). Signs answers and
 *   release approvals as `phone-josh`; each use needs Josh's fingerprint or PIN within the
 *   last 30 seconds. It never leaves the phone.
 * - `ferry-poll`: P-256 in Keystore, no fingerprint. Only signs requests to the relay
 *   (`phone-josh-poll`), so the background check can see that something waits. It cannot
 *   answer anything: the channel only takes answers signed by `ferry-signer`.
 * - an X25519 key that opens the asks, kept encrypted under `ferry-relay-x`, a Keystore key
 *   that needs the fingerprint too.
 */
object Signer {
    const val NAME = "phone-josh"
    const val POLL_NAME = "phone-josh-poll"
    private const val SIGN = "ferry-signer"
    private const val POLL = "ferry-poll"
    private const val WRAP = "ferry-relay-x"
    private const val AUTH_SECONDS = 30

    private fun prefs(c: Context) = c.getSharedPreferences("ferry-signer", Context.MODE_PRIVATE)
    private fun ks() = KeyStore.getInstance("AndroidKeyStore").apply { load(null) }

    /** Whether this phone has been made a signer (its keys exist and a key list came back). */
    fun ready(c: Context) = ks().containsAlias(SIGN) && prefs(c).contains("keys")

    /** The relay key list the computer signed at admit time: who to seal answers to. */
    fun keyList(c: Context): JSONObject? = prefs(c).getString("keys", null)?.let { JSONObject(it) }
    fun setKeyList(c: Context, list: JSONObject) = prefs(c).edit().putString("keys", list.toString()).apply()

    /** The home machines' X25519 keys, from the key list. */
    fun homeKeys(c: Context): List<String> {
        val keys = keyList(c)?.optJSONArray("keys") ?: return emptyList()
        return (0 until keys.length()).map { keys.getJSONObject(it) }
            .filter { it.optString("role") == "home" && it.has("encryption_key") }
            .map { it.getString("encryption_key") }
    }

    private fun ecKey(alias: String, auth: Boolean, strongBox: Boolean) {
        val spec = KeyGenParameterSpec.Builder(alias, KeyProperties.PURPOSE_SIGN)
            .setAlgorithmParameterSpec(ECGenParameterSpec("secp256r1"))
            .setDigests(KeyProperties.DIGEST_SHA256)
            .apply {
                if (auth) {
                    setUserAuthenticationRequired(true)
                    setUserAuthenticationParameters(AUTH_SECONDS, KeyProperties.AUTH_BIOMETRIC_STRONG or KeyProperties.AUTH_DEVICE_CREDENTIAL)
                }
                if (strongBox) setIsStrongBoxBacked(true)
            }
            .build()
        KeyPairGenerator.getInstance(KeyProperties.KEY_ALGORITHM_EC, "AndroidKeyStore").apply { initialize(spec) }.generateKeyPair()
    }

    private fun makeEc(alias: String, auth: Boolean) {
        if (ks().containsAlias(alias)) return
        try {
            ecKey(alias, auth, Build.VERSION.SDK_INT >= 28)
        } catch (e: StrongBoxUnavailableException) {
            ecKey(alias, auth, false)
        }
    }

    private fun wrapKey(): SecretKey {
        (ks().getKey(WRAP, null) as? SecretKey)?.let { return it }
        val gen = KeyGenerator.getInstance(KeyProperties.KEY_ALGORITHM_AES, "AndroidKeyStore")
        gen.init(
            KeyGenParameterSpec.Builder(WRAP, KeyProperties.PURPOSE_ENCRYPT or KeyProperties.PURPOSE_DECRYPT)
                .setBlockModes(KeyProperties.BLOCK_MODE_GCM)
                .setEncryptionPaddings(KeyProperties.ENCRYPTION_PADDING_NONE)
                .setUserAuthenticationRequired(true)
                .setUserAuthenticationParameters(AUTH_SECONDS, KeyProperties.AUTH_BIOMETRIC_STRONG or KeyProperties.AUTH_DEVICE_CREDENTIAL)
                .build()
        )
        return gen.generateKey()
    }

    /**
     * Make the keys (once). Call within 30 seconds of a fingerprint: the X25519 key is
     * sealed under the wrap key straight away.
     */
    fun create(c: Context) {
        makeEc(SIGN, auth = true)
        makeEc(POLL, auth = false)
        if (!prefs(c).contains("x_ct")) {
            val (private, public) = Seal.newX25519()
            val cipher = Cipher.getInstance("AES/GCM/NoPadding").apply { init(Cipher.ENCRYPT_MODE, wrapKey()) }
            val ct = cipher.doFinal(private)
            prefs(c).edit()
                .putString("x_ct", Base64.encodeToString(ct, Base64.NO_WRAP))
                .putString("x_iv", Base64.encodeToString(cipher.iv, Base64.NO_WRAP))
                .putString("x_pub", Seal.hex(public))
                .apply()
        }
    }

    /** The X25519 private key; needs a fingerprint in the last 30 seconds. */
    fun openKey(c: Context): ByteArray {
        val p = prefs(c)
        val iv = Base64.decode(p.getString("x_iv", ""), Base64.NO_WRAP)
        val cipher = Cipher.getInstance("AES/GCM/NoPadding").apply { init(Cipher.DECRYPT_MODE, wrapKey(), GCMParameterSpec(128, iv)) }
        return cipher.doFinal(Base64.decode(p.getString("x_ct", ""), Base64.NO_WRAP))
    }

    fun encryptionKey(c: Context): String = prefs(c).getString("x_pub", "")!!

    /** A Keystore EC public key as an uncompressed SEC1 point, hex: what the roster holds. */
    private fun publicHex(alias: String): String {
        val key = ks().getCertificate(alias).publicKey as ECPublicKey
        fun b32(n: BigInteger) = n.toByteArray().let { if (it.size > 32) it.copyOfRange(it.size - 32, it.size) else ByteArray(32 - it.size) + it }
        return Seal.hex(byteArrayOf(4) + b32(key.w.affineX) + b32(key.w.affineY))
    }

    fun signerKey() = publicHex(SIGN)
    fun pollKey() = publicHex(POLL)

    /** Sign with the answer key (fingerprint within 30 s) or the poll key; DER hex, low-S. */
    fun sign(payload: String, poll: Boolean = false): String {
        val key = ks().getKey(if (poll) POLL else SIGN, null) as PrivateKey
        val der = Signature.getInstance("SHA256withECDSA").run {
            initSign(key)
            update(payload.toByteArray(Charsets.UTF_8))
            sign()
        }
        return Seal.hex(lowS(der))
    }

    private val N = BigInteger("ffffffff00000000ffffffffffffffffbce6faada7179e84f3b9cac2fc632551", 16)

    /** The verifier takes only the low-S form of a signature; Keystore may return either. */
    fun lowS(der: ByteArray): ByteArray {
        // SEQUENCE { INTEGER r, INTEGER s }, short lengths (a P-256 signature is < 128 bytes).
        var i = 2
        val rLen = der[i + 1].toInt(); val r = BigInteger(der.copyOfRange(i + 2, i + 2 + rLen)); i += 2 + rLen
        val sLen = der[i + 1].toInt(); var s = BigInteger(der.copyOfRange(i + 2, i + 2 + sLen))
        if (s <= N.shiftRight(1)) return der
        s = N.subtract(s)
        fun int(n: BigInteger) = n.toByteArray().let { byteArrayOf(2, it.size.toByte()) + it }
        val body = int(r) + int(s)
        return byteArrayOf(0x30, body.size.toByte()) + body
    }

    /** Forget the keys: a lost or handed-over phone is revoked on the computer as well. */
    fun forget(c: Context) {
        listOf(SIGN, POLL, WRAP).forEach { ks().deleteEntry(it) }
        prefs(c).edit().clear().apply()
    }
}
