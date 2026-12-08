package im.ferryman.phone

import org.json.JSONArray
import org.json.JSONObject
import java.security.KeyFactory
import java.security.MessageDigest
import java.security.SecureRandom
import java.security.spec.PKCS8EncodedKeySpec
import java.security.spec.X509EncodedKeySpec
import javax.crypto.Cipher
import javax.crypto.KeyAgreement
import javax.crypto.Mac
import javax.crypto.spec.IvParameterSpec
import javax.crypto.spec.SecretKeySpec

/**
 * The relay's wire formats (ADR 0039), the same bytes as `ferryman_channel::relay` and
 * `questions` in Rust. Pure: no Keystore, no network, so a plain JVM test checks it.
 *
 * Sealing (`ferry-seal-v1`): a random content key seals the body with ChaCha20-Poly1305
 * (12-byte nonce, AAD = the format name); each recipient gets that key sealed under
 * HKDF-SHA256(X25519(ephemeral, recipient), salt = ephemeral || recipient, info = format),
 * with a zero nonce (each slot key is used once).
 */
object Seal {
    const val FORMAT = "ferry-seal-v1"
    private val random = SecureRandom()
    // DER prefixes that wrap a raw 32-byte X25519 key (RFC 8410).
    private val X509_PREFIX = hex("302a300506032b656e032100")
    private val PKCS8_PREFIX = hex("302e020100300506032b656e04220420")

    fun hex(s: String): ByteArray = ByteArray(s.length / 2) { s.substring(it * 2, it * 2 + 2).toInt(16).toByte() }
    fun hex(b: ByteArray): String = b.joinToString("") { "%02x".format(it) }
    fun sha256(b: ByteArray): ByteArray = MessageDigest.getInstance("SHA-256").digest(b)
    private fun sha256hex(s: String) = hex(sha256(s.toByteArray(Charsets.UTF_8)))

    /** A new X25519 key pair as raw (private, public) bytes. */
    fun newX25519(): Pair<ByteArray, ByteArray> {
        // Any 32 random bytes are an X25519 private key (RFC 7748 clamps them on use), which
        // avoids key-generator APIs that differ between Android versions and the JVM.
        val private = ByteArray(32).also { random.nextBytes(it) }
        return private to publicOf(private)
    }

    private fun publicKey(raw: ByteArray) = KeyFactory.getInstance("XDH").generatePublic(X509EncodedKeySpec(X509_PREFIX + raw))
    private fun privateKey(raw: ByteArray) = KeyFactory.getInstance("XDH").generatePrivate(PKCS8EncodedKeySpec(PKCS8_PREFIX + raw))

    /** The public half of a raw private key. */
    fun publicOf(private: ByteArray): ByteArray {
        // X25519 with the base point u = 9.
        val agree = KeyAgreement.getInstance("XDH")
        agree.init(privateKey(private))
        agree.doPhase(publicKey(ByteArray(32).also { it[0] = 9 }), true)
        return agree.generateSecret()
    }

    private fun agree(private: ByteArray, peer: ByteArray): ByteArray =
        KeyAgreement.getInstance("XDH").run {
            init(privateKey(private))
            doPhase(publicKey(peer), true)
            generateSecret()
        }

    private fun hkdf(salt: ByteArray, ikm: ByteArray, info: ByteArray): ByteArray {
        val mac = Mac.getInstance("HmacSHA256")
        mac.init(SecretKeySpec(salt, "HmacSHA256"))
        val prk = mac.doFinal(ikm)
        mac.init(SecretKeySpec(prk, "HmacSHA256"))
        return mac.doFinal(info + byteArrayOf(1)).copyOf(32)
    }

    private fun chacha(mode: Int, key: ByteArray, nonce: ByteArray, data: ByteArray, aad: ByteArray?): ByteArray {
        val cipher = try {
            Cipher.getInstance("ChaCha20/Poly1305/NoPadding")
        } catch (e: Exception) {
            Cipher.getInstance("ChaCha20-Poly1305")
        }
        cipher.init(mode, SecretKeySpec(key, "ChaCha20"), IvParameterSpec(nonce))
        if (aad != null) cipher.updateAAD(aad)
        return cipher.doFinal(data)
    }

    private fun slotKey(shared: ByteArray, epk: ByteArray, to: ByteArray) = hkdf(epk + to, shared, FORMAT.toByteArray())

    /** Seal `plain` to each X25519 public key (hex). */
    fun seal(plain: ByteArray, to: List<String>): JSONObject {
        require(to.isNotEmpty()) { "sealed to nobody" }
        val content = ByteArray(32).also { random.nextBytes(it) }
        val nonce = ByteArray(12).also { random.nextBytes(it) }
        val body = chacha(Cipher.ENCRYPT_MODE, content, nonce, plain, FORMAT.toByteArray())
        val slots = JSONArray()
        for (recipient in to) {
            val r = hex(recipient)
            require(r.size == 32) { "not a 32-byte key" }
            val (eph, epk) = newX25519()
            val key = chacha(Cipher.ENCRYPT_MODE, slotKey(agree(eph, r), epk, r), ByteArray(12), content, null)
            slots.put(JSONObject().put("to", hex(r)).put("epk", hex(epk)).put("key", hex(key)))
        }
        return JSONObject().put("format", FORMAT).put("slots", slots).put("nonce", hex(nonce)).put("body", hex(body))
    }

    /** Open a sealed blob with this phone's raw X25519 private key. */
    fun open(sealed: JSONObject, private: ByteArray): ByteArray {
        require(sealed.getString("format") == FORMAT) { "not $FORMAT" }
        val mine = hex(publicOf(private))
        val slots = sealed.getJSONArray("slots")
        val slot = (0 until slots.length()).map { slots.getJSONObject(it) }.firstOrNull { it.getString("to") == mine }
            ?: throw IllegalArgumentException("not sealed to this phone")
        val epk = hex(slot.getString("epk"))
        val content = chacha(Cipher.DECRYPT_MODE, slotKey(agree(private, epk), epk, hex(mine)), ByteArray(12), hex(slot.getString("key")), null)
        return chacha(Cipher.DECRYPT_MODE, content, hex(sealed.getString("nonce")), hex(sealed.getString("body")), FORMAT.toByteArray())
    }

    /** `questions::shown_hash`: what the phone showed, hashed by the phone itself. */
    fun shownHash(id: String, text: String, options: List<String>): String {
        val body = StringBuilder("ferryman-shown-v2\n$id\n${sha256hex(text)}\n")
        options.forEach { body.append(sha256hex(it)).append('\n') }
        return sha256hex(body.toString())
    }

    /** `questions::answer_payload`, v2: what the phone's key signs for an answer. */
    fun answerPayload(questionId: String, project: String, by: String, answeredAt: String, shown: String, answer: String) =
        "ferryman-answer-v2\n$questionId\n$project\n$by\n$answeredAt\n$shown\n$answer"

    /** `relay::request_payload`: what a request to the relay signs. */
    fun requestPayload(method: String, pathAndQuery: String, body: ByteArray, at: Long) =
        "ferry-relay-v1\n${method.uppercase()}\n$pathAndQuery\n${hex(sha256(body))}\n$at"

    /** Now, as the answer payload wants it: RFC 3339, UTC, whole seconds. */
    fun nowRfc3339(): String = java.time.Instant.now().truncatedTo(java.time.temporal.ChronoUnit.SECONDS)
        .atOffset(java.time.ZoneOffset.UTC).format(java.time.format.DateTimeFormatter.ofPattern("yyyy-MM-dd'T'HH:mm:ss'+00:00'"))
}
