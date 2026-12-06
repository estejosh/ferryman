package im.ferryman.phone

import android.Manifest
import android.content.Intent
import android.net.Uri
import android.os.Build
import android.os.Bundle
import android.provider.Settings
import android.webkit.WebView
import android.webkit.WebViewClient
import androidx.activity.compose.BackHandler
import androidx.activity.compose.setContent
import androidx.activity.SystemBarStyle
import androidx.activity.enableEdgeToEdge
import androidx.appcompat.app.AppCompatActivity
import androidx.biometric.BiometricManager.Authenticators.BIOMETRIC_STRONG
import androidx.biometric.BiometricPrompt
import androidx.compose.foundation.layout.*
import androidx.compose.foundation.lazy.LazyColumn
import androidx.compose.foundation.lazy.items
import androidx.compose.foundation.rememberScrollState
import androidx.compose.foundation.shape.RoundedCornerShape
import androidx.compose.foundation.text.KeyboardOptions
import androidx.compose.foundation.verticalScroll
import androidx.compose.material3.*
import androidx.compose.runtime.*
import androidx.compose.ui.Alignment
import androidx.compose.ui.Modifier
import androidx.compose.ui.graphics.Color
import androidx.compose.ui.text.font.FontWeight
import androidx.compose.ui.text.input.KeyboardType
import androidx.compose.ui.text.input.PasswordVisualTransformation
import androidx.compose.ui.text.style.TextAlign
import androidx.compose.ui.unit.dp
import androidx.compose.ui.unit.sp
import androidx.compose.ui.viewinterop.AndroidView
import androidx.core.content.ContextCompat
import org.json.JSONObject
import javax.crypto.Cipher

/** One approval waiting for Josh. */
data class Item(val project: String, val id: String, val title: String, val why: String, val options: List<String>)

sealed interface Screen {
    data object Pair : Screen
    data object Locked : Screen
    data object Home : Screen
    data object Dashboard : Screen
}

private val Navy = Color(0xFF0B1320)
private val Panel = Color(0xFF15202E)
private val Accent = Color(0xFF3B82F6)
private val Good = Color(0xFF22C55E)

private val FerryColors = darkColorScheme(
    primary = Accent, onPrimary = Color.White, background = Navy, surface = Panel,
    onSurface = Color(0xFFE6EDF5), onBackground = Color(0xFFE6EDF5), surfaceVariant = Color(0xFF1E2A3A),
)

class MainActivity : AppCompatActivity() {
    private var screen by mutableStateOf<Screen>(Screen.Pair)
    private var token by mutableStateOf<String?>(null)
    private var items by mutableStateOf<List<Item>>(emptyList())
    private var busy by mutableStateOf(false)
    private var message by mutableStateOf<String?>(null)
    private var updateReady by mutableStateOf(false)
    private var pending: Triple<String, String, String>? = null

    override fun onCreate(savedInstanceState: Bundle?) {
        // Dark app: light status and navigation icons, whatever the phone's theme.
        enableEdgeToEdge(
            statusBarStyle = SystemBarStyle.dark(android.graphics.Color.TRANSPARENT),
            navigationBarStyle = SystemBarStyle.dark(android.graphics.Color.TRANSPARENT),
        )
        super.onCreate(savedInstanceState)
        ApprovalsWorker.schedule(this)
        screen = if (Vault.paired(this)) Screen.Locked else Screen.Pair
        // The permission dialog would cancel a fingerprint prompt, so ask first and unlock after.
        if (Build.VERSION.SDK_INT >= 33 &&
            checkSelfPermission(Manifest.permission.POST_NOTIFICATIONS) != android.content.pm.PackageManager.PERMISSION_GRANTED
        ) {
            requestPermissions(arrayOf(Manifest.permission.POST_NOTIFICATIONS), 1)
        } else {
            handle(intent)
        }
        background { updateReady = Api.latestVersion(Vault.base(this)) > BuildConfig.VERSION_CODE }
        setContent { MaterialTheme(colorScheme = FerryColors) { App() } }
    }

    override fun onRequestPermissionsResult(code: Int, perms: Array<out String>, results: IntArray) {
        super.onRequestPermissionsResult(code, perms, results)
        handle(intent)
    }

    override fun onNewIntent(intent: Intent) {
        super.onNewIntent(intent)
        handle(intent)
    }

    private fun handle(intent: Intent) {
        val p = intent.getStringExtra("project")
        val i = intent.getStringExtra("id")
        val a = intent.getStringExtra("answer")
        if (p != null && i != null && a != null) pending = Triple(p, i, a)
        if (Vault.paired(this)) {
            val t = token
            if (t == null) unlock() else pending?.let { (pp, ii, aa) -> pending = null; answer(Item(pp, ii, "", "", emptyList()), aa) }
        }
    }

    // ---------- actions ----------

    private fun pair(base: String, name: String, password: String) {
        busy = true
        message = null
        background {
            val session = Api.passwordLogin(base, name.trim(), password)
            val code = Api.pair(base, session, "${Build.MANUFACTURER} ${Build.MODEL}")
            runOnUiThread {
                fingerprint("Pair this phone", "Your fingerprint will sign you in from now on", Vault.sealCipher()) { cipher ->
                    Vault.setBase(this, base)
                    Vault.store(this, code, cipher)
                    token = session
                    screen = Screen.Home
                    refresh()
                    ApprovalsWorker.schedule(this)
                }
            }
        }
    }

    private fun unlock() {
        val cipher = try {
            Vault.openCipher(this)
        } catch (e: Exception) {
            Vault.forget(this)
            message = "Your fingerprints changed, so pair this phone again."
            screen = Screen.Pair
            return
        }
        fingerprint("Unlock Ferry", "Sign in as ${Vault.name(this)}", cipher) { unlocked ->
            val unlock = Vault.unlock(this, unlocked)
            busy = true
            background {
                val t = Api.login(Vault.base(this), Vault.name(this), Vault.id(this), unlock)
                runOnUiThread {
                    token = t
                    screen = Screen.Home
                    val p = pending
                    pending = null
                    if (p != null) answer(Item(p.first, p.second, "", "", emptyList()), p.third) else refresh()
                }
            }
        }
    }

    private fun refresh() {
        val t = token ?: return
        busy = true
        background {
            val arr = Api.approvals(Vault.base(this), t)
            val list = (0 until arr.length()).map { n ->
                val o = arr.getJSONObject(n)
                val opts = o.optJSONArray("options")
                Item(
                    o.optString("project"), o.optString("id"), o.optString("title"), o.optString("why"),
                    (0 until (opts?.length() ?: 0)).map { opts!!.getString(it) }.ifEmpty { listOf("Approve", "Decline") },
                )
            }
            runOnUiThread { items = list; busy = false }
        }
    }

    private fun answer(item: Item, answer: String) {
        val t = token ?: return
        busy = true
        background {
            Api.answer(Vault.base(this), t, item.project, item.id, answer)
            runOnUiThread {
                message = "$answer sent${if (item.project.isNotEmpty()) " for ${item.project}" else ""}."
                refresh()
            }
        }
    }

    private fun update() {
        if (!packageManager.canRequestPackageInstalls()) {
            startActivity(Intent(Settings.ACTION_MANAGE_UNKNOWN_APP_SOURCES, Uri.parse("package:$packageName")))
            return
        }
        message = "Downloading the update..."
        background { Updater.check(this) }
    }

    // ---------- screens ----------

    @Composable
    private fun App() {
        Surface(Modifier.fillMaxSize(), color = Navy) {
            when (screen) {
                Screen.Pair -> PairScreen()
                Screen.Locked -> LockedScreen()
                Screen.Home -> HomeScreen()
                Screen.Dashboard -> DashboardScreen()
            }
        }
    }

    @Composable
    private fun Header(title: String, subtitle: String? = null, actions: @Composable RowScope.() -> Unit = {}) {
        Row(
            Modifier.fillMaxWidth().padding(horizontal = 20.dp, vertical = 12.dp),
            verticalAlignment = Alignment.CenterVertically,
        ) {
            Column(Modifier.weight(1f)) {
                Text(title, fontSize = 28.sp, fontWeight = FontWeight.Bold, color = Color.White)
                subtitle?.let { Text(it, fontSize = 14.sp, color = Color(0xFF94A3B8)) }
            }
            actions()
        }
    }

    @Composable
    private fun PairScreen() {
        var base by remember { mutableStateOf(Vault.base(this)) }
        var name by remember { mutableStateOf("josh") }
        var password by remember { mutableStateOf("") }
        Column(
            Modifier.fillMaxSize().safeDrawingPadding().imePadding().verticalScroll(rememberScrollState()).padding(24.dp),
            verticalArrangement = Arrangement.spacedBy(16.dp),
        ) {
            Spacer(Modifier.height(24.dp))
            Text("Ferry", fontSize = 40.sp, fontWeight = FontWeight.Bold, color = Color.White)
            Text(
                "Pair this phone once with your dashboard password. After that your fingerprint signs you in, " +
                    "and approvals come to you as notifications. Your password is not kept on the phone.",
                fontSize = 16.sp, color = Color(0xFFB6C2D1),
            )
            OutlinedTextField(name, { name = it }, label = { Text("Your name") }, singleLine = true, modifier = Modifier.fillMaxWidth())
            OutlinedTextField(
                password, { password = it }, label = { Text("Dashboard password") }, singleLine = true,
                visualTransformation = PasswordVisualTransformation(),
                keyboardOptions = KeyboardOptions(keyboardType = KeyboardType.Password),
                modifier = Modifier.fillMaxWidth(),
            )
            OutlinedTextField(base, { base = it }, label = { Text("Dashboard address") }, singleLine = true, modifier = Modifier.fillMaxWidth())
            message?.let { Text(it, color = Color(0xFFFCA5A5)) }
            Button(
                onClick = { pair(base.trimEnd('/'), name, password) },
                enabled = !busy && password.isNotBlank(),
                modifier = Modifier.fillMaxWidth().height(56.dp),
                shape = RoundedCornerShape(14.dp),
            ) { Text(if (busy) "Pairing..." else "Pair this phone", fontSize = 18.sp) }
        }
    }

    @Composable
    private fun LockedScreen() {
        Column(
            Modifier.fillMaxSize().safeDrawingPadding().padding(24.dp),
            verticalArrangement = Arrangement.Center, horizontalAlignment = Alignment.CenterHorizontally,
        ) {
            Text("Ferry", fontSize = 40.sp, fontWeight = FontWeight.Bold, color = Color.White)
            Spacer(Modifier.height(8.dp))
            Text("Signed in as ${Vault.name(this@MainActivity)} on this phone", color = Color(0xFF94A3B8))
            Spacer(Modifier.height(32.dp))
            message?.let { Text(it, color = Color(0xFFFCA5A5), textAlign = TextAlign.Center); Spacer(Modifier.height(12.dp)) }
            Button(
                onClick = { unlock() }, enabled = !busy,
                modifier = Modifier.fillMaxWidth().height(56.dp), shape = RoundedCornerShape(14.dp),
            ) { Text(if (busy) "Signing in..." else "Unlock with fingerprint", fontSize = 18.sp) }
        }
    }

    @Composable
    private fun HomeScreen() {
        var menu by remember { mutableStateOf(false) }
        Column(Modifier.fillMaxSize().safeDrawingPadding()) {
            Header("Approvals", if (items.isEmpty()) null else "${items.size} waiting for you") {
                TextButton(onClick = { refresh() }, enabled = !busy) { Text("Refresh") }
                Box {
                    TextButton(onClick = { menu = true }) { Text("More") }
                    DropdownMenu(menu, { menu = false }) {
                        DropdownMenuItem({ Text("Open full dashboard") }, { menu = false; screen = Screen.Dashboard })
                        DropdownMenuItem({ Text("Check for an update") }, { menu = false; update() })
                        DropdownMenuItem({ Text("Unpair this phone") }, {
                            menu = false; Vault.forget(this@MainActivity); token = null; screen = Screen.Pair
                        })
                    }
                }
            }
            if (busy) LinearProgressIndicator(Modifier.fillMaxWidth().padding(horizontal = 20.dp))
            if (updateReady) {
                Card(
                    Modifier.fillMaxWidth().padding(horizontal = 16.dp, vertical = 6.dp),
                    colors = CardDefaults.cardColors(containerColor = Color(0xFF1E3A5F)),
                ) {
                    Row(Modifier.padding(16.dp), verticalAlignment = Alignment.CenterVertically) {
                        Text("A new version of Ferry is ready.", Modifier.weight(1f), color = Color.White)
                        Button(onClick = { update() }) { Text("Update") }
                    }
                }
            }
            message?.let {
                Text(it, Modifier.padding(horizontal = 20.dp, vertical = 4.dp), color = Good)
            }
            if (items.isEmpty() && !busy) {
                Column(
                    Modifier.fillMaxSize().padding(32.dp),
                    verticalArrangement = Arrangement.Center, horizontalAlignment = Alignment.CenterHorizontally,
                ) {
                    Text("✓", fontSize = 64.sp, color = Good)
                    Text("Nothing waits for you", fontSize = 22.sp, fontWeight = FontWeight.SemiBold, color = Color.White)
                    Spacer(Modifier.height(8.dp))
                    Text(
                        "New approvals arrive here and as notifications.",
                        color = Color(0xFF94A3B8), textAlign = TextAlign.Center,
                    )
                }
            } else {
                LazyColumn(
                    contentPadding = PaddingValues(16.dp),
                    verticalArrangement = Arrangement.spacedBy(12.dp),
                ) { items(items, key = { it.project + "/" + it.id }) { ApprovalCard(it) } }
            }
        }
    }

    @Composable
    private fun ApprovalCard(item: Item) {
        var open by remember { mutableStateOf(false) }
        Card(
            Modifier.fillMaxWidth(), shape = RoundedCornerShape(18.dp),
            colors = CardDefaults.cardColors(containerColor = Panel),
        ) {
            Column(Modifier.padding(18.dp), verticalArrangement = Arrangement.spacedBy(10.dp)) {
                Text(item.project.uppercase(), fontSize = 12.sp, fontWeight = FontWeight.Bold, color = Accent, letterSpacing = 1.sp)
                Text(item.title, fontSize = 19.sp, fontWeight = FontWeight.SemiBold, color = Color.White)
                if (item.why.isNotBlank()) {
                    Text(
                        item.why, fontSize = 15.sp, color = Color(0xFFB6C2D1),
                        maxLines = if (open) Int.MAX_VALUE else 3,
                    )
                    if (item.why.length > 140) {
                        TextButton(onClick = { open = !open }, contentPadding = PaddingValues(0.dp)) {
                            Text(if (open) "Less" else "More")
                        }
                    }
                }
                val (yes, rest) = item.options.partition { it.equals("approve", true) || it.equals("yes", true) }
                yes.forEach {
                    Button(
                        onClick = { answer(item, it) }, enabled = !busy,
                        modifier = Modifier.fillMaxWidth().height(56.dp), shape = RoundedCornerShape(14.dp),
                        colors = ButtonDefaults.buttonColors(containerColor = Good),
                    ) { Text(it, fontSize = 18.sp, fontWeight = FontWeight.SemiBold) }
                }
                Row(horizontalArrangement = Arrangement.spacedBy(10.dp)) {
                    rest.forEach {
                        OutlinedButton(
                            onClick = { answer(item, it) }, enabled = !busy,
                            modifier = Modifier.weight(1f).height(52.dp), shape = RoundedCornerShape(14.dp),
                        ) { Text(it, fontSize = 16.sp) }
                    }
                }
            }
        }
    }

    @Composable
    private fun DashboardScreen() {
        BackHandler { screen = Screen.Home }
        Column(Modifier.fillMaxSize().safeDrawingPadding()) {
            Row(Modifier.fillMaxWidth().padding(8.dp), verticalAlignment = Alignment.CenterVertically) {
                TextButton(onClick = { screen = Screen.Home }) { Text("< Approvals") }
            }
            val t = token
            AndroidView(
                factory = { ctx ->
                    WebView(ctx).apply {
                        settings.javaScriptEnabled = true
                        settings.domStorageEnabled = true
                        var injected = false
                        webViewClient = object : WebViewClient() {
                            override fun onPageFinished(view: WebView, url: String) {
                                if (!injected && t != null) {
                                    injected = true
                                    view.evaluateJavascript(
                                        "sessionStorage.setItem('ferryman.dashboard.token', ${JSONObject.quote(t)}); location.reload();",
                                        null,
                                    )
                                }
                            }
                        }
                        loadUrl(Vault.base(ctx))
                    }
                },
                modifier = Modifier.fillMaxSize(),
            )
        }
    }

    // ---------- plumbing ----------

    private fun fingerprint(title: String, subtitle: String, cipher: Cipher, then: (Cipher) -> Unit) {
        val prompt = BiometricPrompt(this, ContextCompat.getMainExecutor(this),
            object : BiometricPrompt.AuthenticationCallback() {
                override fun onAuthenticationSucceeded(result: BiometricPrompt.AuthenticationResult) {
                    result.cryptoObject?.cipher?.let(then)
                }

                override fun onAuthenticationError(code: Int, msg: CharSequence) {
                    busy = false
                    val cancelled = code == BiometricPrompt.ERROR_USER_CANCELED ||
                        code == BiometricPrompt.ERROR_NEGATIVE_BUTTON || code == BiometricPrompt.ERROR_CANCELED
                    message = if (cancelled) null else msg.toString()
                }
            })
        prompt.authenticate(
            BiometricPrompt.PromptInfo.Builder()
                .setTitle(title).setSubtitle(subtitle)
                .setAllowedAuthenticators(BIOMETRIC_STRONG)
                .setNegativeButtonText("Cancel")
                .build(),
            BiometricPrompt.CryptoObject(cipher),
        )
    }

    private fun background(work: () -> Unit) = Thread {
        try {
            work()
        } catch (e: Api.SignedOut) {
            runOnUiThread {
                busy = false
                token = null
                if (Vault.paired(this)) {
                    message = "Signed out. Unlock again."
                    screen = Screen.Locked
                } else {
                    message = e.message
                }
            }
        } catch (e: java.io.IOException) {
            runOnUiThread {
                busy = false
                message = "Can't reach your dashboard. Check this phone is connected to Tailscale, then try again."
            }
        } catch (e: Exception) {
            runOnUiThread { busy = false; message = e.message ?: e.toString() }
        }
    }.start()
}
