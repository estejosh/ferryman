package im.ferryman.phone

import android.content.Context
import android.security.keystore.KeyGenParameterSpec
import android.security.keystore.KeyProperties
import android.util.Base64
import java.security.KeyStore
import javax.crypto.Cipher
import javax.crypto.KeyGenerator
import javax.crypto.SecretKey
import javax.crypto.spec.GCMParameterSpec

/**
 * What the phone keeps. The unlock secret (it opens Josh's operator key on beastly) is
 * encrypted by a Keystore key that only a fresh fingerprint can use; the notify secret only
 * reads what waits for approval, so it is kept plainly for the background check.
 */
object Vault {
    private const val KEY = "ferry-unlock"

    private fun prefs(c: Context) = c.getSharedPreferences("ferry", Context.MODE_PRIVATE)

    /** The saved computer address, or "" when there is none Ferry can use. */
    fun base(c: Context): String = Address.normalize(prefs(c).getString("base", "")) ?: ""

    /**
     * The address to use, finding one when the saved one is blank or unusable: the first of
     * [Address.FALLBACKS] that answers is saved. Blocking (it may try the network).
     */
    fun ensureBase(c: Context): String {
        base(c).takeIf { it.isNotEmpty() }?.let { return it }
        val found = Address.find(null) { Api.answers(it) } ?: return ""
        setBase(c, found)
        return found
    }
    fun setBase(c: Context, base: String) = prefs(c).edit().putString("base", base).apply()
    fun paired(c: Context) = prefs(c).contains("unlock_ct")
    fun name(c: Context) = prefs(c).getString("name", "")!!
    fun id(c: Context) = prefs(c).getString("id", "")!!

    /** Tag this phone's calls with its id and build (Api.app). */
    fun tag(c: Context) { Api.app = id(c).takeIf { it.isNotEmpty() }?.let { "$it/${BuildConfig.VERSION_CODE}" } ?: "" }
    fun notifyHeader(c: Context): String? =
        if (paired(c)) "${name(c)}:${id(c)}:${prefs(c).getString("notify", "")}" else null

    /** Pairings made since the PIN fallback have a key the phone's PIN also opens. */
    fun pinAllowed(c: Context) = prefs(c).getBoolean("pin_ok", false)

    fun seen(c: Context): Set<String> = prefs(c).getStringSet("seen", emptySet())!!
    fun setSeen(c: Context, ids: Set<String>) = prefs(c).edit().putStringSet("seen", ids).apply()

    /** When the background check last heard from the computer (0 = never). */
    fun lastHeard(c: Context) = prefs(c).getLong("heard", 0L)
    fun setLastHeard(c: Context, at: Long) = prefs(c).edit().putLong("heard", at).apply()

    fun forget(c: Context) {
        val base = base(c)
        BoardStore.of(c).forget()
        prefs(c).edit().clear().putString("base", base).apply()
        KeyStore.getInstance("AndroidKeyStore").apply { load(null) }.deleteEntry(KEY)
    }

    private fun key(): SecretKey {
        val ks = KeyStore.getInstance("AndroidKeyStore").apply { load(null) }
        (ks.getKey(KEY, null) as? SecretKey)?.let { return it }
        val gen = KeyGenerator.getInstance(KeyProperties.KEY_ALGORITHM_AES, "AndroidKeyStore")
        gen.init(
            KeyGenParameterSpec.Builder(KEY, KeyProperties.PURPOSE_ENCRYPT or KeyProperties.PURPOSE_DECRYPT)
                .setBlockModes(KeyProperties.BLOCK_MODE_GCM)
                .setEncryptionPaddings(KeyProperties.ENCRYPTION_PADDING_NONE)
                .setUserAuthenticationRequired(true)
                .setUserAuthenticationParameters(0, KeyProperties.AUTH_BIOMETRIC_STRONG or KeyProperties.AUTH_DEVICE_CREDENTIAL)
                .setInvalidatedByBiometricEnrollment(true)
                .build()
        )
        return gen.generateKey()
    }

    /** A cipher for sealing a new pairing; the fingerprint prompt unlocks it. */
    fun sealCipher(): Cipher = Cipher.getInstance("AES/GCM/NoPadding").apply { init(Cipher.ENCRYPT_MODE, key()) }

    /** A cipher for opening the stored unlock secret; the fingerprint prompt unlocks it. */
    fun openCipher(c: Context): Cipher {
        val iv = Base64.decode(prefs(c).getString("unlock_iv", ""), Base64.NO_WRAP)
        return Cipher.getInstance("AES/GCM/NoPadding").apply {
            init(Cipher.DECRYPT_MODE, key(), GCMParameterSpec(128, iv))
        }
    }

    /** The relay this phone calls, and the owner whose routes it uses (see [Pairing]). */
    fun relay(c: Context): String = Pairing.relayOf(prefs(c).getString("relay", ""))
    fun owner(c: Context): String = prefs(c).getString("owner", "")!!

    /** Keep a pairing code ([Pairing], v1 or v2) with an authenticated cipher. */
    fun store(c: Context, code: String, cipher: Cipher) {
        val p = requireNotNull(Pairing.parse(code)) { "not a Ferry pairing code" }
        val ct = cipher.doFinal(p.unlock.toByteArray())
        prefs(c).edit()
            .putString("name", p.name).putString("id", p.id).putString("notify", p.notify)
            .putString("relay", p.relay).putString("owner", p.owner)
            .putString("unlock_ct", Base64.encodeToString(ct, Base64.NO_WRAP))
            .putString("unlock_iv", Base64.encodeToString(cipher.iv, Base64.NO_WRAP))
            .putBoolean("pin_ok", true)
            .apply()
    }

    fun unlock(c: Context, cipher: Cipher): String =
        String(cipher.doFinal(Base64.decode(prefs(c).getString("unlock_ct", ""), Base64.NO_WRAP)))
}
