package im.ferryman.phone

import android.Manifest
import android.content.Intent
import android.os.Build
import android.os.Bundle
import android.os.Handler
import android.os.Looper
import android.webkit.WebView
import android.webkit.WebViewClient
import android.widget.Toast
import androidx.appcompat.app.AlertDialog
import androidx.appcompat.app.AppCompatActivity
import androidx.biometric.BiometricManager.Authenticators.BIOMETRIC_STRONG
import androidx.biometric.BiometricPrompt
import androidx.core.content.ContextCompat
import org.json.JSONObject
import javax.crypto.Cipher

/**
 * The beastly dashboard, signed in by fingerprint. First run: Josh signs in with his
 * password once, and the app offers to pair; from then on a fingerprint opens a session.
 * An answer tapped on a notification arrives here as extras and is sent after the fingerprint.
 */
class MainActivity : AppCompatActivity() {
    private lateinit var web: WebView
    private var tokenToInject: String? = null
    private var offeredPairing = false
    private val main = Handler(Looper.getMainLooper())

    override fun onCreate(savedInstanceState: Bundle?) {
        super.onCreate(savedInstanceState)
        web = WebView(this)
        setContentView(web)
        web.settings.javaScriptEnabled = true
        web.settings.domStorageEnabled = true
        web.webViewClient = object : WebViewClient() {
            override fun onPageFinished(view: WebView, url: String) = afterLoad()
        }
        if (Build.VERSION.SDK_INT >= 33) {
            requestPermissions(arrayOf(Manifest.permission.POST_NOTIFICATIONS), 1)
        }
        ApprovalsWorker.schedule(this)
        start(intent)
    }

    override fun onNewIntent(intent: Intent) {
        super.onNewIntent(intent)
        start(intent)
    }

    private fun start(intent: Intent) {
        if (!Vault.paired(this)) {
            web.loadUrl(Vault.base(this))
            return
        }
        val project = intent.getStringExtra("project")
        val id = intent.getStringExtra("id")
        val answer = intent.getStringExtra("answer")
        val title = if (answer != null) "$answer: $id" else "Open Ferry"
        val cipher = try {
            Vault.openCipher(this)
        } catch (e: Exception) {
            // A new fingerprint enrolled invalidates the key: pair again with the password.
            Vault.forget(this)
            toast("Fingerprints changed, so sign in with your password once to pair again")
            web.loadUrl(Vault.base(this))
            return
        }
        fingerprint(title, cipher) { unlocked ->
            val unlock = Vault.unlock(this, unlocked)
            background {
                val token = Api.login(Vault.base(this), Vault.name(this), Vault.id(this), unlock)
                if (project != null && id != null && answer != null) {
                    Api.answer(Vault.base(this), token, project, id, answer)
                    main.post { toast("$answer sent for $project") }
                }
                main.post {
                    tokenToInject = token
                    web.loadUrl(Vault.base(this))
                }
            }
        }
    }

    private fun afterLoad() {
        tokenToInject?.let { t ->
            tokenToInject = null
            web.evaluateJavascript(
                "sessionStorage.setItem('ferryman.dashboard.token', ${JSONObject.quote(t)}); location.reload();",
                null,
            )
            return
        }
        if (!Vault.paired(this)) watchForPasswordSignIn()
    }

    /** Unpaired: once Josh has signed in with his password, offer to pair this phone. */
    private fun watchForPasswordSignIn() {
        if (offeredPairing) return
        web.evaluateJavascript("sessionStorage.getItem('ferryman.dashboard.token')") { raw ->
            val token = raw?.trim('"')?.takeIf { it.isNotBlank() && it != "null" }
            if (token == null) {
                main.postDelayed({ watchForPasswordSignIn() }, 3000)
                return@evaluateJavascript
            }
            offeredPairing = true
            AlertDialog.Builder(this)
                .setTitle("Use your fingerprint from now on?")
                .setMessage(
                    "This phone gets its own key to your dashboard, opened only by your fingerprint. " +
                        "Your password and master key stay on beastly. Unpair it any time on Teammates."
                )
                .setPositiveButton("Pair this phone") { _, _ -> pair(token) }
                .setNegativeButton("Not now", null)
                .show()
        }
    }

    private fun pair(token: String) {
        background {
            val code = Api.pair(Vault.base(this), token, "${Build.MANUFACTURER} ${Build.MODEL}")
            main.post {
                fingerprint("Pair this phone", Vault.sealCipher()) { cipher ->
                    Vault.store(this, code, cipher)
                    toast("Paired. Your fingerprint signs you in from now on.")
                    ApprovalsWorker.schedule(this)
                }
            }
        }
    }

    private fun fingerprint(title: String, cipher: Cipher, then: (Cipher) -> Unit) {
        val prompt = BiometricPrompt(this, ContextCompat.getMainExecutor(this),
            object : BiometricPrompt.AuthenticationCallback() {
                override fun onAuthenticationSucceeded(result: BiometricPrompt.AuthenticationResult) {
                    result.cryptoObject?.cipher?.let(then)
                }

                override fun onAuthenticationError(code: Int, msg: CharSequence) = toast(msg.toString())
            })
        prompt.authenticate(
            BiometricPrompt.PromptInfo.Builder()
                .setTitle(title)
                .setAllowedAuthenticators(BIOMETRIC_STRONG)
                .setNegativeButtonText("Cancel")
                .build(),
            BiometricPrompt.CryptoObject(cipher),
        )
    }

    private fun background(work: () -> Unit) = Thread {
        try {
            work()
        } catch (e: Exception) {
            main.post { toast(e.message ?: e.toString()) }
        }
    }.start()

    private fun toast(text: String) = Toast.makeText(this, text, Toast.LENGTH_LONG).show()
}
