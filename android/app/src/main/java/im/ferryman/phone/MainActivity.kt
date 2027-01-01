package im.ferryman.phone

import android.Manifest
import android.content.Intent
import android.content.pm.PackageManager
import android.net.Uri
import android.os.Build
import android.os.Bundle
import android.os.Handler
import android.os.Looper
import android.provider.Settings
import androidx.activity.SystemBarStyle
import androidx.activity.compose.BackHandler
import androidx.activity.compose.setContent
import androidx.activity.enableEdgeToEdge
import androidx.appcompat.app.AppCompatActivity
import androidx.biometric.BiometricManager.Authenticators.BIOMETRIC_STRONG
import androidx.biometric.BiometricManager.Authenticators.DEVICE_CREDENTIAL
import androidx.biometric.BiometricPrompt
import androidx.compose.animation.core.Animatable
import androidx.compose.animation.core.LinearEasing
import androidx.compose.animation.core.animateFloat
import androidx.compose.animation.core.infiniteRepeatable
import androidx.compose.animation.core.rememberInfiniteTransition
import androidx.compose.animation.core.tween
import androidx.compose.foundation.Canvas
import androidx.compose.ui.focus.FocusRequester
import androidx.compose.ui.focus.focusRequester
import androidx.compose.ui.geometry.Offset
import androidx.compose.ui.geometry.Size
import androidx.compose.ui.graphics.Brush
import androidx.compose.ui.graphics.ColorFilter
import androidx.compose.ui.graphics.Path
import androidx.compose.ui.graphics.drawscope.rotate
import androidx.compose.ui.graphics.drawscope.translate
import androidx.compose.ui.hapticfeedback.HapticFeedbackType
import androidx.compose.ui.platform.LocalConfiguration
import androidx.compose.ui.platform.LocalHapticFeedback
import androidx.compose.ui.res.painterResource
import androidx.compose.ui.text.font.FontFamily
import androidx.compose.ui.semantics.Role
import java.util.Calendar
import kotlin.math.PI
import kotlin.math.atan
import kotlin.math.cos
import kotlin.math.sin
import androidx.compose.foundation.background
import androidx.compose.foundation.clickable
import androidx.compose.foundation.layout.*
import androidx.compose.foundation.lazy.LazyColumn
import androidx.compose.foundation.lazy.items
import androidx.compose.foundation.lazy.rememberLazyListState
import androidx.compose.foundation.rememberScrollState
import androidx.compose.foundation.shape.CircleShape
import androidx.compose.foundation.shape.RoundedCornerShape
import androidx.compose.foundation.text.KeyboardActions
import androidx.compose.foundation.text.KeyboardOptions
import androidx.compose.ui.text.input.ImeAction
import androidx.compose.foundation.verticalScroll
import androidx.compose.material.icons.Icons
import androidx.compose.material.icons.filled.Check
import androidx.compose.material.icons.filled.DateRange
import androidx.compose.material.icons.filled.Email
import androidx.compose.material.icons.filled.Delete
import androidx.compose.material.icons.filled.Send
import androidx.compose.material.icons.filled.Settings
import androidx.compose.material.icons.filled.ShoppingCart
import androidx.compose.ui.graphics.vector.ImageVector
import androidx.core.app.NotificationManagerCompat
import com.google.mlkit.vision.barcode.common.Barcode
import com.google.mlkit.vision.codescanner.GmsBarcodeScannerOptions
import com.google.mlkit.vision.codescanner.GmsBarcodeScanning
import androidx.compose.material.icons.filled.Lock
import androidx.compose.material.icons.filled.MoreVert
import androidx.compose.material.icons.filled.Refresh
import androidx.compose.material.icons.filled.Warning
import androidx.compose.material3.*
import androidx.compose.material3.pulltorefresh.PullToRefreshBox
import androidx.compose.runtime.*
import androidx.compose.ui.Alignment
import androidx.compose.ui.Modifier
import androidx.compose.ui.draw.clip
import androidx.compose.ui.graphics.Color
import androidx.compose.ui.text.font.FontWeight
import androidx.compose.ui.text.input.KeyboardType
import androidx.compose.ui.text.input.KeyboardCapitalization
import androidx.compose.ui.text.input.PasswordVisualTransformation
import androidx.compose.ui.text.input.VisualTransformation
import androidx.compose.ui.text.style.TextAlign
import androidx.compose.ui.text.style.TextOverflow
import androidx.compose.ui.unit.dp
import androidx.compose.ui.unit.sp
import androidx.core.content.ContextCompat
import kotlinx.coroutines.delay
import org.json.JSONArray
import org.json.JSONObject
import java.text.DateFormat
import java.util.Date
import javax.crypto.Cipher

/** One question waiting for Josh. */
data class Item(val project: String, val id: String, val title: String, val why: String, val options: List<String>, val kind: String = "", val details: String = "") {
    val key get() = "$project/$id"
    val who get() = project.replaceFirstChar { it.uppercase() }

    /** Another tool's own confirmation (root on a server): only this phone's key counts, never the computer's. */
    val phoneOnly get() = id.startsWith("confirm-")

    /** Helpers write "Recommendation: ... Why: ..."; split it so each part gets its own label. */
    private val parts get() = Regex("""^Recommendation:\s*(.*?)\s*Why:\s*(.*)$""", RegexOption.DOT_MATCHES_ALL).find(why.trim())
    val suggest get() = parts?.groupValues?.get(1)
    val reason get() = parts?.groupValues?.get(2) ?: why
    val risk get() = riskOf("$title $why")

    /** The plain-words card, one part a line: what it is, what each button does, what Ferryman suggests. */
    val lines: List<Pair<String?, String>> get() = why.lines().filter { it.isNotBlank() }.map { line ->
        LABELS.firstOrNull { line.startsWith("$it: ") }?.let { it to line.removePrefix("$it: ") } ?: (null to line)
    }

    companion object {
        private val LABELS = listOf("If you approve", "If you decline", "Ferryman suggests")
    }
}

/** What approving could cost, in plain words, so a risky question never looks like a harmless one. */
data class Risk(val label: String, val colour: Color, val icon: ImageVector, val strong: Boolean = true)

// ponytail: keyword guess from the question's words; a risk field on ferry_ask_human when helpers set it reliably.
fun riskOf(text: String): Risk? {
    val t = text.lowercase()
    fun has(vararg w: String) = w.any { Regex("""\b$it""").containsMatchIn(t) }
    return when {
        has("delete", "remove", "wipe", "erase", "drop") -> Risk("Deletes something", Color(0xFFF87171), Icons.Filled.Delete)
        has("token", "password", "secret", "api key", "login", "credential", "private key") -> Risk("Shares a secret", Color(0xFFFBBF24), Icons.Filled.Lock)
        has("pay", "spend", "cost", "purchase", "subscription", "buy") || t.contains("$") -> Risk("Costs money", Color(0xFFFBBF24), Icons.Filled.ShoppingCart)
        has("email", "post", "publish", "tweet", "public") -> Risk("Reaches outside", Color(0xFFFBBF24), Icons.Filled.Send)
        has("merge", "deploy", "release", "production", "restart") -> Risk("Changes what is running", Color(0xFF60A5FA), Icons.Filled.Settings, strong = false)
        else -> null
    }
}

/** An answer Josh gave on this phone, kept for "Recent answers". */
data class Past(val who: String, val title: String, val answer: String, val at: Long, val why: String = "")

sealed interface Screen {
    data object Pair : Screen
    data object Locked : Screen
    data object Home : Screen
    data object Board : Screen
    data object Stuck : Screen
    data object Allowance : Screen
}

internal val Navy = Color(0xFF0B1320)
internal val Panel = Color(0xFF15202E)
// Light blue with navy text on buttons: 7:1 both as a button and as link text on the navy (WCAG AA).
internal val Accent = Color(0xFF60A5FA)
internal val Good = Color(0xFF22C55E)
internal val Muted = Color(0xFF94A3B8)
internal val Body = Color(0xFFD5DEEA)
internal val Bad = Color(0xFFFCA5A5)

private val FerryColors = darkColorScheme(
    primary = Accent, onPrimary = Navy, background = Navy, surface = Panel,
    onSurface = Color(0xFFE6EDF5), onBackground = Color(0xFFE6EDF5), surfaceVariant = Color(0xFF1E2A3A),
    surfaceContainer = Panel, surfaceContainerHigh = Color(0xFF1E2A3A),
)

internal val Display = FontFamily.Serif

/** Each project keeps its own colour, everywhere it shows. */
private val Tints = listOf(0xFF38BDF8, 0xFFA78BFA, 0xFFF472B6, 0xFFFB923C, 0xFF34D399, 0xFFFACC15).map { Color(it) }
private fun tint(project: String) = Tints[Math.floorMod(project.lowercase().hashCode(), Tints.size)]

private fun greeting() = when (Calendar.getInstance().get(Calendar.HOUR_OF_DAY)) {
    in 5..11 -> "Good morning"
    in 12..17 -> "Good afternoon"
    in 18..22 -> "Good evening"
    else -> "Up late"
}

private const val UNDO_MS = 10000L
private const val CHAT_OPEN_MS = 30 * 60 * 1000L
private const val MIC = 2
private const val TAILSCALE = "com.tailscale.ipn"
private const val SUPPORT = "support@ferryman.im"
private const val NO_INTERNET = "Your phone has no internet. Check Wi-Fi or mobile data, then try again."
private const val AWAY = "Your home computer isn't reachable right now, so Ferry is using ferryvps. Answers apply when it's back."
private const val OFFLINE = "Can't reach your computer. Check it is switched on, and that Tailscale is on in this phone."

/**
 * Why the last connection failed, in plain words, plus the exact error under "Details"
 * (7 Dec: the app said "Can't reach" while Chrome on the same phone reached the computer).
 */
object Why {
    @Volatile var detail: String = ""

    fun of(e: Throwable): String {
        detail = ("${e.javaClass.simpleName}: ${e.message ?: ""}".trim() +
            Api.lastAddress.let { if (it.isEmpty()) "" else " (address $it)" })
        return when (e) {
            is Api.NoAddress -> Address.MISSING
            is java.net.UnknownHostException -> "This phone can't find your computer's address. Open Tailscale and check it says Connected."
            is javax.net.ssl.SSLException, is java.security.cert.CertificateException ->
                "This phone didn't accept your computer's security certificate."
            is java.net.SocketTimeoutException -> "Your computer took too long to answer. Try again in a minute."
            is java.net.ConnectException -> "Your computer turned the connection away. Ferry on it may be restarting; try again in a minute."
            // The computer answered: say what it said, never "can't reach".
            is Api.Refused -> e.message ?: "Your computer said no (${e.code})."
            else -> OFFLINE
        }
    }
}

class MainActivity : AppCompatActivity() {
    private var screen by mutableStateOf<Screen>(Screen.Pair)
    private var token by mutableStateOf<String?>(null)
    private var items by mutableStateOf<List<Item>>(emptyList())
    private var busy by mutableStateOf(false)
    private var error by mutableStateOf<String?>(null)
    private var offline by mutableStateOf(false)
    private var offlineWhy by mutableStateOf(OFFLINE)
    /** Good news or a calm status line: never shown in the red box. */
    private var notice by mutableStateOf<String?>(null)
    private var updated by mutableStateOf<Long?>(null)
    private var updateReady by mutableStateOf(false)
    private var addressOpen by mutableStateOf(false)
    private var updateLater by mutableStateOf(false)
    private var updating by mutableStateOf(false)
    private var gap by mutableStateOf(SignerGap())
    private var history by mutableStateOf<List<Past>>(emptyList())

    /** An answer shown as sent but held back for UNDO_MS, so a slip can be taken back. */
    private var held by mutableStateOf<Pair<List<Item>, String>?>(null)
    private val main = Handler(Looper.getMainLooper())
    private var lastFingerprint = 0L
    private var notifOn by mutableStateOf(true)
    /** Android lets Ferry check in the background; otherwise it holds alerts back for hours while the phone lies still. */
    private var backgroundOn by mutableStateOf(true)

    /** Home is off and the asks came through the relay (ADR 0039); answers go back the same way. */
    private var relayMode by mutableStateOf(false)
    private var relayAsks: Map<String, Relay.Ask> = emptyMap()
    private var relayKey: ByteArray? = null

    // Chat (the concierge): 0 = Chat, 1 = Approvals. Chat opens first.
    private var tab by mutableIntStateOf(0)
    private var chatHome: List<ChatLine> = emptyList()
    private var chatLines by mutableStateOf<List<ChatLine>>(emptyList())
    private var chatAsks: List<Relay.Ask> = emptyList()
    private var chatNote by mutableStateOf<String?>(null)
    private var chatAt = 0L
    private var chatBusy = false
    private var browserOpen by mutableStateOf(false)
    private var resumed = false
    private var recording by mutableStateOf(false)
    private var playingKey by mutableStateOf<String?>(null)
    private val recorder by lazy { Recorder(this) }
    private val player by lazy { Player(this) { playingKey = it } }

    private val board by lazy {
        BoardModel(
            BoardStore.of(this), { Vault.base(this) }, { token },
            why = { if (noInternet()) NO_INTERNET else if (it is java.io.IOException) Why.of(it) else "Ferry couldn't read the board. Try again." },
            lock = {
                token = null; tab = 2
                notice = "For your safety Ferry locked itself. Your fingerprint takes you back to your board."
                screen = Screen.Locked
            },
        )
    }
    /** The fingerprint was right but the computer is away: the phone's own copy of the board can be read. */
    private var savedBoard by mutableStateOf(false)

    override fun onResume() {
        super.onResume()
        // Re-checked each time: the person may have just turned them on in Settings.
        notifOn = NotificationManagerCompat.from(this).areNotificationsEnabled()
        backgroundOn = getSystemService(android.os.PowerManager::class.java).isIgnoringBatteryOptimizations(packageName)
        resumed = true
        Updater.showing = true
        updating = false
        checkVersion()
    }

    override fun onPause() {
        super.onPause()
        resumed = false
        if (recording) chatRecord(false)
        player.stop()
    }
    private val send = Runnable { held?.let { (batch, answer) -> held = null; deliver(batch, answer) } }

    override fun onCreate(savedInstanceState: Bundle?) {
        // Dark app: light status and navigation icons, whatever the phone's theme.
        enableEdgeToEdge(
            statusBarStyle = SystemBarStyle.dark(android.graphics.Color.TRANSPARENT),
            navigationBarStyle = SystemBarStyle.dark(android.graphics.Color.TRANSPARENT),
        )
        super.onCreate(savedInstanceState)
        history = loadHistory()
        tab = intent?.getIntExtra("tab", 0) ?: 0
        ApprovalsWorker.schedule(this)
        screen = if (Vault.paired(this)) Screen.Locked else Screen.Pair
        // Ask for notifications only once the phone is set up (it means nothing before), and
        // before a fingerprint prompt: the permission dialog would cancel one.
        if (!opened(intent) && !askNotifications()) start()
        Vault.tag(this)
        setContent { MaterialTheme(colorScheme = FerryColors) { App() } }
    }

    override fun onRequestPermissionsResult(code: Int, perms: Array<out String>, results: IntArray) {
        super.onRequestPermissionsResult(code, perms, results)
        if (code == MIC) chatNote = if (results.firstOrNull() == PackageManager.PERMISSION_GRANTED) "Microphone allowed. Hold the button to talk." else "Voice notes need the microphone. Allow it in Settings."
        else start()
    }

    override fun onNewIntent(intent: Intent) {
        super.onNewIntent(intent)
        tab = intent.getIntExtra("tab", 0)
        if (!opened(intent)) { if (token != null) refresh() else start() }
    }

    /** A code to pair with, from a scanned QR, shown in the code field. */
    private var incoming by mutableStateOf<String?>(null)

    /** ferry://pair?base=...&ticket=... from the dashboard's QR: pair straight away. */
    private fun opened(intent: Intent?): Boolean {
        val data = intent?.data ?: return false
        if (data.scheme != "ferry" || data.host != "pair" || Vault.paired(this)) return false
        val base = Address.normalize(data.getQueryParameter("base")) ?: return false
        val ticket = data.getQueryParameter("ticket") ?: return false
        return pairWith(base, ticket)
    }

    private fun pairWith(base: String, ticket: String): Boolean {
        Vault.setBase(this, base)
        incoming = ticket
        screen = Screen.Pair
        pair(base, "", "", ticket)
        return true
    }

    /** The phone's camera reads the square on the computer: https://<computer>/phone/pair#CODE. */
    private fun scan() {
        error = null
        val options = GmsBarcodeScannerOptions.Builder().setBarcodeFormats(Barcode.FORMAT_QR_CODE).build()
        GmsBarcodeScanning.getClient(this, options).startScan()
            .addOnSuccessListener { code ->
                val link = Uri.parse(code.rawValue ?: "")
                val ticket = link.fragment
                val ok = link.path == "/phone/pair" && !ticket.isNullOrBlank() &&
                    pairWith("${link.scheme}://${link.encodedAuthority}", ticket)
                if (!ok) error = "That square isn't a Ferry code. On your computer, press \"Pair a phone with a code\" and scan the square it shows."
            }
            .addOnFailureListener {
                error = "The camera couldn't start. Tap \"Can't scan? Type the code instead\"."
            }
    }

    /** A person to write to: opens the phone's mail app, addressed to support. */
    private fun getHelp() {
        val mail = Intent(Intent.ACTION_SENDTO, Uri.parse("mailto:$SUPPORT"))
            .putExtra(Intent.EXTRA_SUBJECT, "Ferry phone app: help")
        try { startActivity(mail) } catch (e: Exception) { /* no mail app: the address is on screen */ }
    }

    private fun getTailscale() {
        val store = Intent(Intent.ACTION_VIEW, Uri.parse("market://details?id=$TAILSCALE"))
        try { startActivity(store) } catch (e: Exception) {
            startActivity(Intent(Intent.ACTION_VIEW, Uri.parse("https://play.google.com/store/apps/details?id=$TAILSCALE")))
        }
    }

    override fun onStop() {
        super.onStop()
        Updater.showing = false
        // Out of sight: the moment a new version can go in without interrupting him.
        if (updateReady && held == null) ApprovalsWorker.schedule(this)
        // Leaving the app sends a held answer now rather than losing it.
        if (held != null) { main.removeCallbacks(send); send.run() }
    }

    /** True when it asked (start() then runs from the result). */
    private fun askNotifications(): Boolean {
        if (!Vault.paired(this) || Build.VERSION.SDK_INT < 33 ||
            checkSelfPermission(Manifest.permission.POST_NOTIFICATIONS) == PackageManager.PERMISSION_GRANTED
        ) return false
        requestPermissions(arrayOf(Manifest.permission.POST_NOTIFICATIONS), 1)
        return true
    }

    private fun start() {
        if (Vault.paired(this) && token == null) unlock()
    }

    // ---------- actions ----------

    /** Pair with a code from the computer (no password here), or with the name and password. */
    private fun pair(base: String, name: String, password: String, ticket: String = "") {
        busy = true
        error = null
        background {
            val label = "${Build.MANUFACTURER} ${Build.MODEL}"
            val code = if (ticket.isNotBlank()) {
                try {
                    Api.claim(base, ticket, label)
                } catch (e: Api.SignedOut) {
                    throw RuntimeException("That code didn't work. Codes work once, for 10 minutes: make a new one on your computer.")
                }
            } else {
                val s = try {
                    Api.passwordLogin(base, name.trim(), password)
                } catch (e: Api.SignedOut) {
                    throw RuntimeException("That name or password didn't work. Check them and try again.")
                }
                Api.pair(base, s, label)
            }
            val p = code.split(":")
            // A malformed code (an old computer, a cut-off reply) must not crash the app.
            if (p.size != 5 || p[0] != "ferry1") throw RuntimeException("Your computer's Ferry gave an answer this app doesn't understand. Update Ferry on your computer, then try again.")
            val session = Api.login(base, p[1], p[2], p[3])
            runOnUiThread {
                val seal = try { Vault.sealCipher() } catch (e: Exception) {
                    busy = false
                    error = "This phone needs a screen lock (fingerprint or PIN) before Ferry can keep your key safe. Set one in Settings, then try again."
                    return@runOnUiThread
                }
                fingerprint("Last step: your fingerprint", "From now on your fingerprint opens Ferry", seal) { cipher ->
                    try {
                        Vault.store(this, code, cipher!!)
                    } catch (e: Exception) {
                        busy = false
                        error = "Setting up didn't finish. Try again."
                        return@fingerprint
                    }
                    Vault.setBase(this, base)
                    token = session
                    screen = Screen.Home
                    refresh()
                    ApprovalsWorker.schedule(this)
                    askNotifications()
                }
            }
        }
    }

    private fun unlock() {
        error = null
        val cipher = try {
            Vault.openCipher(this)
        } catch (e: Exception) {
            Vault.forget(this)
            error = "Your fingerprints changed on this phone, so Ferry needs setting up again. It takes a minute."
            screen = Screen.Pair
            return
        }
        fingerprint("Open Ferry", null, cipher) { unlocked ->
            val unlock = try { Vault.unlock(this, unlocked!!) } catch (e: Exception) {
                // The key no longer opens what it sealed: start again rather than crash.
                Vault.forget(this)
                error = "Ferry needs setting up again on this phone. It takes a minute."
                screen = Screen.Pair
                return@fingerprint
            }
            busy = true
            background {
                val t = try {
                    Api.login(Vault.ensureBase(this), Vault.name(this), Vault.id(this), unlock)
                } catch (e: Exception) {
                    // The computers are off, out of reach or failing: a signer phone carries on
                    // through the relay, inside the 30 seconds this fingerprint opened its keys for.
                    val down = e is java.io.IOException || (e is Api.Refused && e.code >= 500)
                    if (down && !Signer.ready(this)) runOnUiThread { savedBoard = BoardStore.of(this).lastAt() > 0 }
                    if (!down || !Signer.ready(this)) throw e
                    relayKey = Signer.openKey(this)
                    runOnUiThread { relayMode = true; notice = AWAY; screen = Screen.Home; refresh() }
                    return@background
                }
                // Opened now, inside this fingerprint's 30 seconds: if beastly drops out later
                // in this session, Ferry carries on through ferryvps without asking again.
                val key = if (Signer.ready(this)) runCatching { Signer.openKey(this) }.getOrNull() else null
                runOnUiThread {
                    relayMode = false
                    relayKey = key
                    token = t
                    notice = null
                    savedBoard = false
                    screen = Screen.Home
                    refresh()
                }
            }
        }
    }

    private fun refresh() {
        if (relayMode) return refreshFromRelay()
        val t = token ?: return
        busy = true
        background {
            val arr = try {
                Api.approvals(Vault.base(this), t)
            } catch (e: java.io.IOException) {
                // Home computer out of reach, but this phone is a signer: carry on through ferryvps, calmly.
                if (!Signer.ready(this)) {
                    // An answer is kept and the notice says so: no red alarm next to it.
                    if (queued().isEmpty()) throw e
                    runOnUiThread { busy = false; offline = true; error = null }
                    return@background
                }
                runOnUiThread { busy = false; toRelay() }
                return@background
            }
            val sending = queued().map { it.getString("key") }.toSet()
            sendQueued(t)
            runOnUiThread { board.sendKept() }
            val list = (0 until arr.length()).map { n ->
                val o = arr.getJSONObject(n)
                val opts = o.optJSONArray("options")
                Item(
                    o.optString("project"), o.optString("id"), o.optString("title"), o.optString("why"),
                    (0 until (opts?.length() ?: 0)).map { opts!!.getString(it) }.ifEmpty { listOf("Approve", "Decline") },
                    o.optString("kind"), if (o.isNull("details")) "" else o.optString("details"),
                )
            }
            // A phone that cannot answer every kind of card says so here, not by failing later.
            val missing = if (Signer.ready(this)) runCatching { Api.signerGap(Vault.base(this), t) }.getOrDefault(SignerGap()) else SignerGap()
            runOnUiThread {
                gap = missing
                // One this phone signed shows again only if it still waits ten minutes later.
                val signed = answered().filterValues { it > System.currentTimeMillis() - Relay.TAKES }
                items = list.filter { it.key !in sending && !(it.phoneOnly && it.key in signed) }
                busy = false; offline = false; error = null; Why.detail = ""; updated = System.currentTimeMillis()
            }
        }
    }

    /** Beastly is out of reach: carry on through ferryvps (ADR 0039). The keys that open the
     *  asks need a fingerprint from the last 30 seconds, so without them it asks for one. */
    private fun toRelay() {
        if (relayKey != null) {
            relayMode = true; offline = false; notice = AWAY
            refreshFromRelay()
        } else {
            relayMode = false; token = null
            notice = "Your home computer isn't reachable. Open Ferry with your fingerprint to carry on through ferryvps."
            screen = Screen.Locked
        }
    }

    // Answers that could not be sent yet: kept on the phone, sent by themselves, never asked again.
    private fun queued(): List<JSONObject> = try {
        val a = JSONArray(getSharedPreferences("ferry", MODE_PRIVATE).getString("queued", "[]"))
        (0 until a.length()).map { a.getJSONObject(it) }
    } catch (e: Exception) {
        emptyList()
    }

    private fun setQueued(q: List<JSONObject>) =
        getSharedPreferences("ferry", MODE_PRIVATE).edit().putString("queued", JSONArray(q).toString()).apply()

    private fun queue(item: Item, answer: String) = setQueued(
        queued().filter { it.getString("key") != item.key } + JSONObject()
            .put("key", item.key).put("project", item.project).put("id", item.id)
            .put("title", item.title).put("why", item.why).put("answer", answer),
    )

    /** What this phone answered through ferryvps and when, so a list made before it landed can't bring the card back. */
    private fun answered(): Map<String, Long> = try {
        val o = JSONObject(getSharedPreferences("ferry", MODE_PRIVATE).getString("answered", "{}")!!)
        o.keys().asSequence().associateWith { o.getLong(it) }
    } catch (e: Exception) {
        emptyMap()
    }

    private fun remember(sent: List<Item>) {
        val now = System.currentTimeMillis()
        val kept = answered().filterValues { it > now - 45L * 24 * 3600 * 1000 } + sent.associate { it.key to now }
        getSharedPreferences("ferry", MODE_PRIVATE).edit().putString("answered", JSONObject(kept).toString()).apply()
    }

    private fun unqueue(key: String) = setQueued(queued().filter { it.getString("key") != key })

    /** Straight to beastly, on a background thread that just reached it. */
    private fun sendQueued(t: String) {
        for (q in queued()) {
            try {
                Api.answer(Vault.base(this), t, q.getString("project"), q.getString("id"), q.getString("answer"))
            } catch (e: java.io.IOException) {
                return
            } catch (e: Api.Refused) {
                // Already answered elsewhere, or the question is gone: nothing left to send.
            }
            unqueue(q.getString("key"))
            runOnUiThread {
                history = (listOf(Past(Item(q.getString("project"), q.getString("id"), q.getString("title"), q.getString("why"), emptyList()).who,
                    q.getString("title"), q.getString("answer"), System.currentTimeMillis(), "Sent when your computer was back.")) + history).take(20)
                saveHistory(history)
                notice = "Your kept answer went to your computer."
            }
        }
    }

    private fun refreshFromRelay() {
        val key = relayKey ?: return
        busy = true
        background {
            // Home again? Then straight to it.
            val t = token
            if (t != null && runCatching { Api.approvals(Vault.base(this), t) }.isSuccess) {
                runOnUiThread { relayMode = false; notice = null; refresh() }
                return@background
            }
            // Signed in through ferryvps only (no session with the computer): once it answers
            // again, one fingerprint signs in there and sends what was kept.
            if (t == null && Api.answers(Vault.base(this))) {
                runOnUiThread {
                    relayMode = false; relayKey = null; busy = false
                    notice = "Your home computer is back. Open with your fingerprint to carry on there."
                    screen = Screen.Locked
                }
                return@background
            }
            val asks = Relay.asks(key, answered())
            runOnUiThread {
                relayAsks = asks.associateBy { "${it.project}/${it.id}" }
                val waiting = queued()
                val carried = waiting.filter { it.getString("key") in relayAsks }
                val held = waiting.size - carried.size
                items = asks.map {
                    val options = it.options.ifEmpty { listOf("Approve", "Decline") }
                    if (it.title.isEmpty()) Item(it.project, it.id, it.text, "", options, it.kind)
                    else Item(it.project, it.id, it.title, it.body, options, it.kind, it.text)
                }
                    .filter { i -> waiting.none { it.getString("key") == i.key } }
                busy = false; offline = false; error = null; Why.detail = ""; updated = System.currentTimeMillis()
                if (held > 0) notice = (if (held == 1) "1 answer needs" else "$held answers need") +
                    " your home computer. It goes by itself when the computer is back."
                // Kept answers that say the same go together, under one fingerprint.
                carried.firstOrNull()?.getString("answer")?.let { a ->
                    deliverByRelay(carried.filter { it.getString("answer") == a }.map { q ->
                        Item(q.getString("project"), q.getString("id"), q.getString("title"), q.getString("why"), emptyList())
                    }, a)
                }
            }
        }
    }

    /** Make this phone a signer: its own keys, put on every project by the computer (ADR 0039). */
    private fun makeSigner() {
        val t = token ?: return
        fingerprint("Make this phone a signer", "Your phone will approve with its own key, even when your computers are off.", null) {
            busy = true
            background {
                Signer.create(this)
                val list = Api.makeSigner(Vault.base(this), t, Signer.signerKey(), Signer.pollKey(), Signer.encryptionKey(this))
                Signer.setKeyList(this, list)
                val key = runCatching { Signer.openKey(this) }.getOrNull()
                runOnUiThread {
                    // The computer just answered, so any older "can't reach" is stale.
                    busy = false; offline = false; error = null; Why.detail = ""; relayKey = key
                    notice = "This phone is now a signer. When your computers are off, open Ferry as usual: questions come through ferryvps."
                }
            }
        }
    }

    /** One fingerprint, and this phone can answer every kind of card, PC on or off (ADR 0039). */
    private fun closeGap() {
        val t = token ?: return
        val g = gap
        fingerprint("Approve everything from this phone", if (g.keep) "Your main computer keeps your signing key, to finish setups you approve" else "For the next 30 days", null) {
            busy = true
            background {
                if (g.renew) Signer.setKeyList(this, Api.makeSigner(Vault.base(this), t, Signer.signerKey(), Signer.pollKey(), Signer.encryptionKey(this)))
                if (g.keep) Api.custodyOn(Vault.base(this), t)
                runOnUiThread {
                    gap = SignerGap()
                    notice = "Done. You can answer every kind of card from this phone."
                    refresh()
                }
            }
        }
    }

    /** Every answer asks for the fingerprint, every time, naming the exact answer and card
     *  (ADR 0039, 9 Dec 2026): every kind of question is signed here, so none rides on an
     *  earlier touch. A group of the same question across projects takes one fingerprint
     *  for all of them, its prompt naming the action and how many. Then hold for Undo. */
    private fun answer(batch: List<Item>, answer: String) {
        val go = {
            if (held != null) { main.removeCallbacks(send); send.run() }
            held = batch to answer
            main.postDelayed(send, UNDO_MS)
        }
        val item = Groups.merged(batch)
        fingerprint(prompt(batch, answer), item.risk?.let { "${it.label}: ${item.title}" } ?: item.title, null) { go() }
    }

    /** "Approve for Idle-ish?", or for a group "Approve all: Change the engine policy in 34 projects". */
    private fun prompt(batch: List<Item>, answer: String) =
        if (batch.size == 1) "$answer for ${batch[0].who}?" else "$answer all: ${Groups.action(batch)} in ${Groups.merged(batch).who}"

    private fun undo() {
        main.removeCallbacks(send)
        held = null
    }

    /**
     * Send each answer of [batch] with [one], in turn. Once the connection drops, this answer
     * and the rest are kept on the phone and sent by themselves later, as a single answer is:
     * a group is never half lost. Returns what went and what was kept.
     */
    private fun sendEach(batch: List<Item>, answer: String, one: (Item) -> Unit): Pair<List<Item>, List<Item>> {
        val sent = mutableListOf<Item>()
        val kept = mutableListOf<Item>()
        var refused: Api.Refused? = null
        for ((n, item) in batch.withIndex()) {
            if (kept.isNotEmpty()) { queue(item, answer); kept += item; continue }
            try {
                one(item); sent += item
            } catch (e: java.io.IOException) {
                queue(item, answer); kept += item
            } catch (e: Api.Refused) {
                if (batch.size == 1) throw e
                refused = e
            } catch (e: Api.SignedOut) {
                if (batch.size > 1) batch.drop(n).forEach { queue(it, answer) }
                throw e
            }
        }
        refused?.let { r -> runOnUiThread { error = "One of the projects didn't take it: ${r.message}" } }
        return sent to kept
    }

    /**
     * Sign these here, home or away: the computer would answer with its own copy of the key,
     * which such a question refuses. Never kept for later: if it can't go now, the card stays.
     */
    private fun deliverOwn(batch: List<Item>, answer: String) {
        if (!Signer.ready(this)) { error = "Make this phone a signer first. Nothing was approved."; return }
        background {
            try {
                val key = relayKey ?: Signer.openKey(this)
                val asks = Relay.asks(key, answered()).associateBy { "${it.project}/${it.id}" }
                val bodies = batch.map { item ->
                    item to Relay.sign(this, asks[item.key]
                        ?: throw Api.Refused(404, "This question isn't on ferryvps yet, or it is over. Wait a minute and try again."), answer)
                }
                bodies.forEach { (item, body) -> Relay.post(body); remember(listOf(item)) }
                runOnUiThread {
                    items = items.filter { i -> batch.none { it.key == i.key } }
                    val m = Groups.merged(batch)
                    history = (listOf(Past(m.who, m.title, answer, System.currentTimeMillis(), "Signed by this phone.")) + history).take(20)
                    saveHistory(history)
                    notice = "Sent, signed by this phone. It applies within a minute."
                }
            } catch (e: android.security.keystore.UserNotAuthenticatedException) {
                runOnUiThread { error = "The fingerprint ran out before it was signed. Nothing was sent. Try again." }
            } catch (e: java.io.IOException) {
                runOnUiThread { error = "Couldn't reach ferryvps, so this may not have been sent. Check your connection and try again." }
            }
        }
    }

    private fun deliver(batch: List<Item>, answer: String) {
        val own = batch.filter { it.phoneOnly }
        if (own.isNotEmpty()) {
            deliverOwn(own, answer)
            val rest = batch - own.toSet()
            return if (rest.isEmpty()) Unit else deliver(rest, answer)
        }
        if (relayMode) return deliverByRelay(batch, answer)
        val t = token ?: return
        background {
            // Never lost and never asked again: what can't go now is kept on the phone, sent
            // through ferryvps or to the computer as soon as one is reachable.
            val (sent, kept) = sendEach(batch, answer) { Api.answer(Vault.base(this), t, it.project, it.id, answer) }
            runOnUiThread {
                val gone = (sent + kept).map { it.key }.toSet()
                items = items.filter { it.key !in gone }
                if (sent.isNotEmpty()) {
                    val m = Groups.merged(sent)
                    history = (listOf(Past(m.who, m.title, answer, System.currentTimeMillis(), m.why)) + history).take(20)
                    saveHistory(history)
                }
                if (kept.isEmpty()) refresh()
                else if (Signer.ready(this)) toRelay()
                else notice = "Your answer to ${Groups.merged(kept).who} (${done(answer)}) is kept on this phone. It goes to your computer by itself when it's back."
            }
        }
    }

    private fun deliverByRelay(batch: List<Item>, answer: String) {
        val asks = relayAsks
        val (known, lost) = batch.partition { it.key in asks }
        lost.forEach { queue(it, answer) }
        if (known.isEmpty()) return
        val send = {
            background {
                // Each answer signed on its own, exactly as a single one, all inside the one
                // fingerprint's 30 seconds before any is posted (posting 34 can outlast it).
                // One the window ran out on is kept, and signed at the next fingerprint.
                val bodies = mutableMapOf<String, ByteArray>()
                try {
                    known.forEach { bodies[it.key] = Relay.sign(this, asks.getValue(it.key), answer) }
                } catch (e: android.security.keystore.UserNotAuthenticatedException) {
                }
                val (sent, kept) = sendEach(known, answer) { Relay.post(bodies[it.key] ?: throw java.io.IOException("not signed in time")) }
                sent.forEach { unqueue(it.key) }
                remember(sent)
                val more = kept.isEmpty() && queued().any { it.getString("key") in relayAsks }
                runOnUiThread {
                    val gone = (sent + kept).map { it.key }.toSet()
                    items = items.filter { it.key !in gone }
                    if (sent.isNotEmpty()) {
                        val m = Groups.merged(sent)
                        history = (listOf(Past(m.who, m.title, answer, System.currentTimeMillis(), "Sent through the relay; it applies when a computer is on.")) + history).take(20)
                        saveHistory(history)
                    }
                    if (kept.isNotEmpty()) {
                        notice = "Your answer to ${Groups.merged(kept).who} (${done(answer)}) is kept on this phone. It goes by itself when the phone is online again."
                    } else {
                        if (more) refreshFromRelay()
                        notice = "Sent. It applies as soon as one of your computers is on."
                    }
                }
            }
        }
        // answer() took this card's own fingerprint moments ago; the answer key needs one from
        // the last 30 seconds, so only a slow Undo window asks again. A group needs time to
        // sign each answer (StrongBox: up to ~300 ms each), so it asks sooner.
        if (System.currentTimeMillis() - lastFingerprint > 25_000 - 300L * (known.size - 1)) {
            fingerprint(prompt(known, answer), Groups.merged(known).title, null) { send() }
        } else {
            send()
        }
    }

    // ---------- chat ----------

    private fun chatUnlocked() = System.currentTimeMillis() - chatAt < CHAT_OPEN_MS

    private fun chatUnlock() = fingerprint("Open your chat", null, null) { chatRefresh() }

    /** Read the relay (lists, outbox) and show the conversation. Off the main thread. */
    private fun chatRefresh() {
        val key = relayKey ?: return
        if (chatBusy || !resumed) return
        chatBusy = true
        Thread {
            try {
                Outbox.flush(this)
                val (asks, lines) = Relay.fetch(key, answered())
                chatHome = lines
                // Nothing new to buzz about for what Josh is looking at now.
                lines.filter { !it.mine }.maxOfOrNull { it.at }?.let { getSharedPreferences("ferry", MODE_PRIVATE).edit().putString("chat_notified", it).apply() }
                val shown = Chat.show(listOf(lines), Outbox.lines(this))
                runOnUiThread {
                    chatLines = shown; chatAsks = asks; chatNote = null
                    relayAsks = relayAsks + asks.associateBy { "${it.project}/${it.id}" }
                }
            } catch (e: Exception) {
                runOnUiThread { chatNote = "Can't reach the relay. Trying again." }
            } finally {
                chatBusy = false
            }
        }.start()
    }

    private fun chatSend(text: String, audio: ByteArray? = null, secs: Int = 0) {
        Thread {
            try {
                val env = Chat.envelope(Chat.newId(), text, Seal.nowRfc3339(), Signer.POLL_NAME, audio, secs, audio != null) { Signer.sign(it, poll = true) }
                Outbox.save(this, env)
                if (Outbox.post(this, env)) Outbox.save(this, env, posted = true)
                val shown = Chat.show(listOf(chatHome), Outbox.lines(this))
                runOnUiThread { chatLines = shown; chatNote = null }
            } catch (e: Exception) {
                runOnUiThread { chatNote = "Couldn't send that. Try again." }
            }
        }.start()
    }

    private fun chatRecord(on: Boolean) {
        if (on) {
            if (checkSelfPermission(Manifest.permission.RECORD_AUDIO) != PackageManager.PERMISSION_GRANTED) {
                requestPermissions(arrayOf(Manifest.permission.RECORD_AUDIO), MIC); return
            }
            player.stop()
            recording = recorder.start()
            if (!recording) chatNote = "The microphone is busy. Try again."
        } else if (recording) {
            recording = false
            val got = recorder.stop()
            when {
                got == null -> chatNote = "Hold the button while you speak."
                Chat.voiceTooLong(got.second) || got.first.size > Chat.MAX_AUDIO_BYTES -> chatNote = Chat.TOO_LONG
                else -> chatSend("", got.first, got.second)
            }
        }
    }

    private fun chatPlay(l: ChatLine) {
        val a = l.audio ?: return
        try { player.toggle(l.key, a) } catch (e: Exception) { chatNote = "Couldn't play that voice note." }
    }

    private fun askFor(b: ChatButton): Item? =
        items.firstOrNull { it.project == b.project && it.id == b.question }
            ?: chatAsks.firstOrNull { it.project == b.project && it.id == b.question }
                ?.let { Item(it.project, it.id, it.text, "", it.options.ifEmpty { listOf("Approve", "Decline") }, it.kind) }

    /** A button is an answer to an existing ask: the same path, the same fingerprint. */
    private fun chatPress(b: ChatButton) {
        val item = askFor(b) ?: run { chatNote = "That question isn't waiting any more."; return }
        answer(listOf(item), b.answer)
    }

    @Composable
    private fun HomeTabs() {
        Scaffold(
            containerColor = Navy, contentWindowInsets = WindowInsets(0, 0, 0, 0),
            bottomBar = {
                Column {
                    // On every tab, so a new version is never missed (15 Dec).
                    if (updateReady && !updateLater) UpdateCard()
                    NavigationBar(containerColor = Panel) {
                        NavigationBarItem(tab == 0, { tab = 0 }, { Icon(Icons.Filled.Email, null) }, label = { Text("Chat") })
                        // Josh, 15 Dec: the board one tap away, in the app, never a web page.
                        NavigationBarItem(tab == 2, { tab = 2 }, { Icon(Icons.Filled.DateRange, null) }, label = { Text("Board") })
                        NavigationBarItem(tab == 1, { tab = 1 }, { Icon(Icons.Filled.Check, null) },
                            label = { Text(if (items.isEmpty()) "Approvals" else "Approvals (${Groups.group(items).size})") })
                    }
                }
            },
        ) { pad ->
            Box(Modifier.fillMaxSize().padding(bottom = pad.calculateBottomPadding())) {
                if (tab == 2) {
                    val prefs = getSharedPreferences("ferry", MODE_PRIVATE)
                    BoardScreen(
                        board, back = null, openWithFinger = { tab = 2; relayMode = false; relayKey = null; notice = null; screen = Screen.Locked; unlock() },
                        hintSeen = prefs.getBoolean("board_hint", false), sawHint = { prefs.edit().putBoolean("board_hint", true).apply() },
                    )
                } else if (tab == 1) HomeScreen() else ChatScreen(
                    chatLines, relayKey != null, chatNote, playingKey, recording,
                    ChatActions(
                        unlock = { chatUnlock() }, poll = { chatRefresh() }, send = { chatSend(it) }, record = { chatRecord(it) },
                        play = { chatPlay(it) }, press = { chatPress(it) }, buttonOpen = { askFor(it) != null }, unlocked = { chatUnlocked() },
                    ),
                ) { held?.let { (batch, a) -> UndoBar(Groups.merged(batch), a) } }
            }
        }
    }

    private fun addBrowser(signer: String, x: String) {
        val t = token ?: run { notice = "Your home computer isn't reachable. Try again when it is."; return }
        fingerprint("Add this browser", "Code ${Chat.webCode(signer, x)}. Only approve if it matches your browser.", null) {
            busy = true
            background {
                Api.addBrowser(Vault.base(this), t, signer, x)
                runOnUiThread { busy = false; browserOpen = false; notice = "The browser is added. It can now chat with your concierge." }
            }
        }
    }

    private fun removeBrowser() {
        val t = token ?: run { notice = "Your home computer isn't reachable. Try again when it is."; return }
        fingerprint("Remove the browser", null, null) {
            busy = true
            background {
                Api.removeBrowser(Vault.base(this), t)
                runOnUiThread { busy = false; browserOpen = false; notice = "The browser is removed." }
            }
        }
    }

    @Composable
    private fun BrowserDialog() {
        var text by remember { mutableStateOf("") }
        val ticket = Chat.parseWebTicket(text)
        AlertDialog(
            onDismissRequest = { browserOpen = false },
            title = { Text("Add a browser") },
            text = {
                Column {
                    Text("In your browser, open the chat page and copy the text it shows. Paste it here, check that the code matches the one in the browser, then approve.", fontSize = 15.sp)
                    OutlinedTextField(text, { text = it }, Modifier.fillMaxWidth().padding(top = 8.dp), placeholder = { Text("Paste the text from the browser") }, maxLines = 4)
                    if (text.isNotBlank() && ticket == null) Text("That isn't the text from the browser's chat page.", color = Bad, fontSize = 14.sp, modifier = Modifier.padding(top = 8.dp))
                    ticket?.let { (s, x) -> Text(Chat.webCode(s, x), fontSize = 32.sp, fontWeight = FontWeight.Bold, modifier = Modifier.padding(top = 12.dp)) }
                    TextButton({ removeBrowser() }) { Text("Remove the browser", color = Bad) }
                }
            },
            confirmButton = { TextButton({ ticket?.let { (s, x) -> addBrowser(s, x) } }, enabled = ticket != null) { Text("Approve") } },
            dismissButton = { TextButton({ browserOpen = false }) { Text("Cancel") } },
        )
    }

    /** Whether beastly has a newer build: asked every time the app comes to the front. */
    private fun checkVersion() = Thread {
        val base = Vault.ensureBase(this)
        if (base.isNotEmpty()) {
            val newer = try { Api.latestVersion(base) > BuildConfig.VERSION_CODE } catch (e: Exception) { false }
            runOnUiThread { updateReady = newer }
        }
    }.start()

    private fun update() {
        if (!packageManager.canRequestPackageInstalls()) {
            // Android asks once whether Ferry may install its own updates.
            startActivity(Intent(Settings.ACTION_MANAGE_UNKNOWN_APP_SOURCES, Uri.parse("package:$packageName")))
            return
        }
        updating = true
        background { Updater.check(this) }
    }

    private fun signOut() {
        Vault.forget(this)
        Signer.forget(this)
        board.forget()
        savedBoard = false
        relayKey = null
        relayMode = false
        token = null
        items = emptyList()
        screen = Screen.Pair
    }

    private fun isApprove(a: String) = a.equals("approve", true) || a.equals("yes", true)

    /** The answer as something done: Approved, Declined, Sent back. */
    private fun done(a: String) = when {
        isApprove(a) -> "Approved"
        a.equals("decline", true) -> "Declined"
        a.equals("send back", true) -> "Sent back"
        else -> a
    }

    // ---------- screens ----------

    @Composable
    private fun App() {
        Surface(Modifier.fillMaxSize(), color = Navy) {
            if (screen == Screen.Board) {
                val prefs = getSharedPreferences("ferry", MODE_PRIVATE)
                BoardScreen(
                    board, back = { screen = if (token == null && !relayMode) Screen.Locked else Screen.Home },
                    openWithFinger = { tab = 2; relayMode = false; relayKey = null; notice = null; screen = Screen.Locked; unlock() },
                    hintSeen = prefs.getBoolean("board_hint", false), sawHint = { prefs.edit().putBoolean("board_hint", true).apply() },
                )
            } else if (screen == Screen.Stuck) {
                StuckScreen()
            } else {
                // A column of readable width on a tablet or an unfolded phone, not lines a foot long.
                Box(Modifier.fillMaxSize(), contentAlignment = Alignment.TopCenter) {
                    Box(Modifier.widthIn(max = 600.dp).fillMaxSize()) {
                        when (screen) {
                            Screen.Pair -> PairScreen()
                            Screen.Locked -> LockedScreen()
                            Screen.Allowance -> AllowanceScreen()
                            else -> HomeTabs()
                        }
                    }
                }
            }
            if (addressOpen) AddressDialog { addressOpen = false }
            if (browserOpen) BrowserDialog()
        }
    }

    /** Settings: the computer's address, prefilled, so a blank or wrong one never strands the phone. */
    @Composable
    private fun AddressDialog(close: () -> Unit) {
        var text by remember { mutableStateOf(Vault.base(this).ifEmpty { Address.FALLBACKS.first() }) }
        var note by remember { mutableStateOf<String?>(null) }
        var checking by remember { mutableStateOf(false) }
        AlertDialog(
            onDismissRequest = close,
            title = { Text("Computer address") },
            text = {
                Column {
                    OutlinedTextField(
                        text, { text = it.trim(); note = null }, label = { Text("Computer address") }, singleLine = true,
                        keyboardOptions = KeyboardOptions(keyboardType = KeyboardType.Uri),
                        modifier = Modifier.fillMaxWidth(),
                    )
                    Spacer(Modifier.height(8.dp))
                    Text(note ?: "Where Ferry reaches your computer. Usually https://beastly.tailbdd0ba.ts.net:8443", fontSize = 14.sp)
                }
            },
            confirmButton = {
                TextButton(enabled = !checking, onClick = {
                    val address = Address.normalize(text)
                    if (address == null) {
                        note = "That doesn't look like an address. It starts with https://, like https://your-computer.ts.net:8443."
                    } else {
                        checking = true
                        note = "Checking..."
                        Thread {
                            val ok = Api.answers(address)
                            runOnUiThread {
                                checking = false
                                if (ok) {
                                    Vault.setBase(this, address)
                                    error = null
                                    close()
                                } else {
                                    note = "Ferry couldn't reach $address. Check Tailscale says Connected, then try again."
                                }
                            }
                        }.start()
                    }
                }) { Text(if (checking) "Checking..." else "Save") }
            },
            dismissButton = {
                TextButton(onClick = {
                    // Find it again from the known addresses.
                    checking = true
                    note = "Looking for your computer..."
                    Thread {
                        val found = Address.find(null) { Api.answers(it) }
                        runOnUiThread {
                            checking = false
                            if (found != null) { text = found; note = "Found it. Tap Save." } else note = "Ferry couldn't find your computer. Check Tailscale says Connected."
                        }
                    }.start()
                }, enabled = !checking) { Text("Find it") }
            },
        )
    }

    /** The ferry riding a moving sea, under a sun by day and a moon and stars by night. */
    @Composable
    private fun Sea(modifier: Modifier = Modifier, horizon: Float = 0.62f, boatSize: Float = 0.3f) {
        val night = remember { Calendar.getInstance().get(Calendar.HOUR_OF_DAY) !in 6..18 }
        val waves = rememberInfiniteTransition(label = "sea")
        val phase by waves.animateFloat(
            0f, 2f * PI.toFloat(), infiniteRepeatable(tween(7000, easing = LinearEasing)), label = "phase",
        )
        val ship = painterResource(R.drawable.ic_notify)
        val stars = remember { val r = java.util.Random(7); List(30) { Offset(r.nextFloat(), r.nextFloat() * 0.5f) } }
        Canvas(modifier) {
            val w = size.width
            val h = size.height
            drawRect(
                Brush.verticalGradient(
                    if (night) listOf(Color(0xFF081428), Color(0xFF16305A)) else listOf(Color(0xFF1C5A93), Color(0xFF4A90C8)),
                ),
            )
            if (night) stars.forEach { drawCircle(Color.White.copy(alpha = 0.6f), 1.4.dp.toPx(), Offset(it.x * w, it.y * h)) }
            val orb = Offset(w * 0.86f, h * (horizon - 0.1f))
            val r = minOf(w, h) * 0.07f
            val glow = if (night) Color(0xFFE2E8F0) else Color(0xFFFCD34D)
            drawCircle(glow.copy(alpha = 0.14f), r * 2.4f, orb)
            drawCircle(glow, r, orb)
            fun y(base: Float, amp: Float, freq: Float, shift: Float, x: Float) =
                base + amp * sin(x / w * 2f * PI.toFloat() * freq + phase * freq.coerceAtLeast(1f) + shift)
            fun wave(base: Float, amp: Float, freq: Float, shift: Float, color: Color) {
                val p = Path().apply {
                    moveTo(0f, h)
                    var x = 0f
                    while (x < w) { lineTo(x, y(base, amp, freq, shift, x)); x += 6f }
                    lineTo(w, y(base, amp, freq, shift, w)); lineTo(w, h); close()
                }
                drawPath(p, color)
            }
            wave(h * horizon, h * 0.025f, 2f, 2.1f, if (night) Color(0xFF1C3D6B) else Color(0xFF2B6AA8))
            // The ferry floats on the middle wave: drawn before it, so the hull sits in the water.
            val bm = h * (horizon + 0.1f)
            val am = h * 0.03f
            run {
                val cx = w * 0.28f
                val ym = y(bm, am, 1f, 0f, cx)
                val slope = am * 2f * PI.toFloat() / w * cos(cx / w * 2f * PI.toFloat() + phase)
                val s = h * boatSize
                rotate(atan(slope) * 90f / PI.toFloat(), Offset(cx, ym)) {
                    translate(cx - s / 2, ym - s * 0.74f) {
                        with(ship) { draw(Size(s, s), colorFilter = ColorFilter.tint(Color.White)) }
                    }
                }
            }
            wave(bm, am, 1f, 0f, if (night) Color(0xFF122B4C) else Color(0xFF1A4775))
            wave(h * minOf(horizon + 0.24f, 0.92f), h * 0.02f, 1.5f, 4f, Navy)
        }
    }

    @Composable
    private fun NoticeBox(text: String, close: () -> Unit) {
        Card(
            Modifier.fillMaxWidth(), shape = RoundedCornerShape(16.dp),
            colors = CardDefaults.cardColors(containerColor = Color(0xFF1D2B3B)),
        ) {
            Row(Modifier.padding(start = 16.dp, top = 8.dp, bottom = 8.dp), verticalAlignment = Alignment.CenterVertically) {
                Text(text, Modifier.weight(1f), color = Color.White, fontSize = 15.sp, lineHeight = 21.sp)
                TextButton(onClick = close) { Text("OK") }
            }
        }
    }

    @Composable
    private fun ErrorBox(text: String, retry: (() -> Unit)? = null) {
        Card(
            Modifier.fillMaxWidth(), shape = RoundedCornerShape(16.dp),
            colors = CardDefaults.cardColors(containerColor = Color(0xFF3B1D24)),
        ) {
            Column(Modifier.padding(16.dp)) {
                Row(verticalAlignment = Alignment.Top) {
                    Icon(Icons.Filled.Warning, null, tint = Bad)
                    Spacer(Modifier.width(12.dp))
                    Text(text, Modifier.weight(1f), color = Color.White, fontSize = 15.sp, lineHeight = 21.sp)
                }
                // The exact error, for support: one tap, never in the way.
                val detail = Why.detail
                if (detail.isNotBlank()) {
                    var open by remember { mutableStateOf(false) }
                    TextButton(onClick = { open = !open }) { Text(if (open) "Hide details" else "Details") }
                    if (open) Text(detail, color = Body, fontSize = 13.sp, lineHeight = 18.sp)
                }
                // One tap to the app that links the phone to the computer, when it is installed.
                val mentions = text.contains("Tailscale")
                val tailscale = if (mentions) packageManager.getLaunchIntentForPackage(TAILSCALE) else null
                if (mentions || retry != null) {
                    Row(Modifier.fillMaxWidth().padding(top = 8.dp), horizontalArrangement = Arrangement.End) {
                        if (tailscale != null) TextButton(onClick = { startActivity(tailscale) }) { Text("Open Tailscale") }
                        else if (mentions) TextButton(onClick = { getTailscale() }) { Text("Get Tailscale") }
                        retry?.let { Button(onClick = it) { Text("Try again") } }
                    }
                }
            }
        }
    }

    @Composable
    private fun PairScreen() {
        var base by remember { mutableStateOf(Vault.base(this)) }
        var name by remember { mutableStateOf("") }
        var password by remember { mutableStateOf("") }
        var show by remember { mutableStateOf(false) }
        var ticket by remember { mutableStateOf(incoming ?: "") }
        // Scanning is the way; typing the code, or the password, are the fallbacks.
        var typed by remember { mutableStateOf(incoming != null) }
        var withPassword by remember { mutableStateOf(false) }
        // On a small phone the boxes open below the fold: focus the first so it scrolls into view.
        val first = remember { FocusRequester() }
        LaunchedEffect(typed, withPassword) { if (typed || withPassword) runCatching { first.requestFocus() } }
        val ready = base.isNotBlank() &&
            if (withPassword) password.isNotBlank() && name.isNotBlank() else ticket.count { it.isLetterOrDigit() } == 8
        val go = {
            val address = Address.normalize(base)
            if (address == null) error = "That computer address doesn't look right. It starts with https://, like https://your-computer.ts.net:8443."
            else pair(address, name, password, if (withPassword) "" else ticket)
        }
        Column(Modifier.fillMaxSize().imePadding().verticalScroll(rememberScrollState())) {
            Sea(Modifier.fillMaxWidth().height(190.dp), horizon = 0.6f, boatSize = 0.26f)
            Column(
                Modifier.navigationBarsPadding().padding(start = 24.dp, end = 24.dp, bottom = 24.dp),
                verticalArrangement = Arrangement.spacedBy(14.dp),
            ) {
                Text("Welcome aboard", fontSize = 36.sp, lineHeight = 42.sp, fontFamily = Display, fontWeight = FontWeight.Bold, color = Color.White)
                Text(
                    "Answer your AI helpers from anywhere. Setting up takes a minute.",
                    fontSize = 17.sp, color = Body, lineHeight = 24.sp,
                )
                if (!withPassword) {
                    Steps(
                        "On your computer, open Ferry and go to the Teammates page.",
                        "Press \"Pair a phone with a code\". A black and white square appears.",
                        if (typed) "Type the code shown beside the square, and the computer's address under it."
                        else "Tap the button below and point this phone's camera at the square.",
                    )
                }
                if (!typed && !withPassword) {
                    Button(
                        onClick = { scan() }, enabled = !busy,
                        modifier = Modifier.fillMaxWidth().height(60.dp), shape = RoundedCornerShape(16.dp),
                    ) {
                        if (busy) {
                            CircularProgressIndicator(Modifier.size(22.dp), color = Navy, strokeWidth = 2.dp)
                            Spacer(Modifier.width(12.dp))
                            Text("Setting up...", fontSize = 18.sp)
                        } else {
                            Text("Scan the square", fontSize = 19.sp, fontWeight = FontWeight.SemiBold)
                        }
                    }
                    Link("Can't scan? Type the code instead", Accent, 15) { typed = true }
                }
                if (typed && !withPassword) {
                    OutlinedTextField(
                        ticket, { t -> ticket = t.filter { it.isLetterOrDigit() || it == '-' }.uppercase().take(9) },
                        label = { Text("Code (8 letters and numbers)") }, singleLine = true,
                        placeholder = { Text("ABCD-2345") },
                        textStyle = LocalTextStyle.current.copy(fontSize = 22.sp, letterSpacing = 3.sp, fontFamily = FontFamily.Monospace),
                        supportingText = { Text("It works once, for 10 minutes. Expired? Press the button on the computer again.") },
                        keyboardOptions = KeyboardOptions(
                            keyboardType = KeyboardType.Ascii, capitalization = KeyboardCapitalization.Characters, imeAction = ImeAction.Next,
                        ),
                        modifier = Modifier.fillMaxWidth().focusRequester(first),
                    )
                }
                if (withPassword) {
                    OutlinedTextField(name, { name = it }, label = { Text("Your name on Ferry") }, singleLine = true, modifier = Modifier.fillMaxWidth().focusRequester(first))
                    OutlinedTextField(
                        password, { password = it }, label = { Text("Your Ferry password") }, singleLine = true,
                        visualTransformation = if (show) VisualTransformation.None else PasswordVisualTransformation(),
                        keyboardOptions = KeyboardOptions(keyboardType = KeyboardType.Password, imeAction = ImeAction.Go),
                        // The keyboard hides the button on small phones, so its Go key sets up too.
                        keyboardActions = KeyboardActions(onGo = { if (!busy && ready) go() }),
                        trailingIcon = { TextButton(onClick = { show = !show }) { Text(if (show) "Hide" else "Show") } },
                        modifier = Modifier.fillMaxWidth(),
                    )
                }
                if (typed || withPassword) {
                    OutlinedTextField(
                        base, { base = it.trim() }, label = { Text("Computer address") }, singleLine = true,
                        placeholder = { Text("https://...") },
                        supportingText = { Text("Shown on your computer, under the code.") },
                        keyboardOptions = KeyboardOptions(keyboardType = KeyboardType.Uri, imeAction = ImeAction.Go),
                        keyboardActions = KeyboardActions(onGo = { if (!busy && ready) go() }),
                        modifier = Modifier.fillMaxWidth(),
                    )
                }
                error?.let { ErrorBox(it) }
                if (typed || withPassword) {
                    Button(
                        onClick = { go() }, enabled = !busy && ready,
                        modifier = Modifier.fillMaxWidth().height(58.dp), shape = RoundedCornerShape(16.dp),
                    ) {
                        if (busy) {
                            CircularProgressIndicator(Modifier.size(22.dp), color = Navy, strokeWidth = 2.dp)
                            Spacer(Modifier.width(12.dp))
                            Text("Setting up...", fontSize = 18.sp)
                        } else {
                            Text("Set up this phone", fontSize = 18.sp, fontWeight = FontWeight.SemiBold)
                        }
                    }
                    if (!ready && !busy) {
                        Text(
                            if (withPassword) "Fill in your name, password and the address to continue."
                            else "Fill in the code and the address to continue.",
                            fontSize = 14.sp, color = Muted,
                        )
                    }
                }
                TailscaleHint()
                Text(
                    "Next, your phone asks for your fingerprint. Then you're done.",
                    fontSize = 14.sp, color = Muted,
                )
                if (!withPassword) {
                    Link("No computer nearby? Use my Ferry password instead", Muted, 14) { withPassword = true; typed = false }
                }
                Link("Stuck? Email $SUPPORT", Accent, 14) { getHelp() }
            }
        }
    }

    /** A line of text that acts as a button: 48dp tall to tap, and read out as a button. */
    @Composable
    private fun Link(text: String, colour: Color, size: Int, onClick: () -> Unit) {
        Text(
            text, color = colour, fontSize = size.sp,
            modifier = Modifier.clip(RoundedCornerShape(8.dp)).clickable(role = Role.Button, onClick = onClick)
                .heightIn(min = 48.dp).wrapContentHeight(Alignment.CenterVertically).padding(vertical = 6.dp),
        )
    }

    @Composable
    private fun Steps(vararg steps: String) {
        Column(verticalArrangement = Arrangement.spacedBy(10.dp)) {
            steps.forEachIndexed { i, s ->
                Row(verticalAlignment = Alignment.Top) {
                    Box(
                        Modifier.size(26.dp).clip(CircleShape).background(Accent.copy(alpha = 0.2f)),
                        contentAlignment = Alignment.Center,
                    ) { Text("${i + 1}", fontSize = 14.sp, fontWeight = FontWeight.Bold, color = Accent) }
                    Spacer(Modifier.width(12.dp))
                    Text(s, Modifier.weight(1f).padding(top = 2.dp), fontSize = 16.sp, color = Body, lineHeight = 22.sp)
                }
            }
        }
    }

    /** Ferry reaches the computer through Tailscale; a stranger may not have it yet. */
    @Composable
    private fun TailscaleHint() {
        if (packageManager.getLaunchIntentForPackage(TAILSCALE) != null) return
        Surface(color = Panel, shape = RoundedCornerShape(16.dp), modifier = Modifier.fillMaxWidth()) {
            Column(Modifier.padding(16.dp)) {
                Text(
                    "Ferry reaches your computer through Tailscale, a free app that links your phone and computer privately. " +
                        "Install it and sign in with the same account as on your computer.",
                    fontSize = 15.sp, color = Body, lineHeight = 21.sp,
                )
                TextButton(onClick = { getTailscale() }, contentPadding = PaddingValues(0.dp)) { Text("Get Tailscale (free)") }
            }
        }
    }

    @Composable
    private fun LockedScreen() {
        var confirm by remember { mutableStateOf(false) }
        val who = Vault.name(this).replaceFirstChar { it.uppercase() }
        Column(Modifier.fillMaxSize(), horizontalAlignment = Alignment.CenterHorizontally) {
            Sea(Modifier.fillMaxWidth().weight(1f), horizon = 0.66f, boatSize = 0.18f)
            Column(
                Modifier.navigationBarsPadding().padding(start = 24.dp, end = 24.dp, bottom = 16.dp),
                horizontalAlignment = Alignment.CenterHorizontally,
            ) {
                Text(
                    "Welcome back, $who", fontSize = 32.sp, lineHeight = 38.sp, fontFamily = Display, fontWeight = FontWeight.Bold,
                    color = Color.White, textAlign = TextAlign.Center,
                )
                Spacer(Modifier.height(8.dp))
                Text(if (Vault.pinAllowed(this@MainActivity)) "Touch the fingerprint sensor to come aboard. Your phone PIN works too." else "Touch the fingerprint sensor to come aboard.", color = Body, fontSize = 16.sp, textAlign = TextAlign.Center)
                Spacer(Modifier.height(4.dp))
                if (error == null) Text("Your questions stay hidden until you unlock.", color = Muted, fontSize = 14.sp, textAlign = TextAlign.Center)
                Spacer(Modifier.height(28.dp))
                error?.let { ErrorBox(it); Spacer(Modifier.height(16.dp)) }
                if (error == null) notice?.let { NoticeBox(it) { notice = null }; Spacer(Modifier.height(16.dp)) }
                Button(
                    onClick = { unlock() }, enabled = !busy,
                    modifier = Modifier.fillMaxWidth().height(58.dp), shape = RoundedCornerShape(16.dp),
                ) {
                    if (error == null) { Icon(Icons.Filled.Lock, null); Spacer(Modifier.width(10.dp)) }
                    Text(
                        if (busy) "Opening..." else if (error != null) "Try again" else "Open with fingerprint",
                        fontSize = 18.sp, fontWeight = FontWeight.SemiBold,
                    )
                }
                if (savedBoard) TextButton(onClick = { error = null; screen = Screen.Board }) {
                    Text("See your board as it was last", fontSize = 16.sp)
                }
                TextButton(onClick = { addressOpen = true }) {
                    Text("Computer address", color = Muted)
                }
                TextButton(onClick = { confirm = true }) {
                    Text("Not $who? Sign this phone out", color = Muted)
                }
            }
        }
        if (confirm) SignOutDialog { confirm = false }
    }

    @Composable
    private fun SignOutDialog(close: () -> Unit) {
        AlertDialog(
            onDismissRequest = close,
            title = { Text("Sign this phone out?") },
            text = {
                Text(
                    "This phone stops getting questions and can no longer answer them. " +
                        "You can set it up again any time with your password. " +
                        "Lost the phone? On your computer, open Teammates and press Unpair beside it.",
                )
            },
            confirmButton = { TextButton(onClick = { close(); signOut() }) { Text("Sign out", color = Bad) } },
            dismissButton = { TextButton(onClick = close) { Text("Keep it") } },
        )
    }

    @OptIn(ExperimentalMaterial3Api::class)
    @Composable
    private fun HomeScreen() {
        var menu by remember { mutableStateOf(false) }
        var confirm by remember { mutableStateOf(false) }
        // Keep the list fresh while it is on screen.
        LaunchedEffect(Unit) { while (true) { delay(30_000); if (held == null) refresh() } }
        val heldKeys = held?.first.orEmpty().map { it.key }.toSet()
        val shown = items.filter { it.key !in heldKeys }
        // The same question filed in many projects is one card (Groups).
        val cards = Groups.group(shown)
        val side = Modifier.padding(horizontal = 16.dp)
        Scaffold(
            containerColor = Navy,
            contentWindowInsets = WindowInsets(0, 0, 0, 0),
            // Below the list, not over it: the answer just given, with time running out to undo it.
            bottomBar = { held?.let { (batch, a) -> UndoBar(Groups.merged(batch), a) } },
        ) { pad ->
            PullToRefreshBox(
                isRefreshing = busy && held == null, onRefresh = { refresh() },
                modifier = Modifier.fillMaxSize().padding(pad),
            ) {
                val list = rememberLazyListState()
                LazyColumn(
                    Modifier.fillMaxSize(), state = list,
                    contentPadding = PaddingValues(bottom = 120.dp),
                    verticalArrangement = Arrangement.spacedBy(14.dp),
                ) {
                    item {
                        // Questions waiting: a slim band, so the first Approve is within reach.
                        val slim = shown.isNotEmpty() || offline
                        Box(Modifier.fillMaxWidth().heightIn(min = if (slim) 228.dp else 290.dp)) {
                            // Sea low and ferry small, so the words sit in clear sky above them.
                            Sea(Modifier.matchParentSize(), horizon = if (slim) 0.76f else 0.68f, boatSize = if (slim) 0.16f else 0.2f)
                            Column(Modifier.statusBarsPadding().padding(start = 20.dp, end = 64.dp, top = if (slim) 16.dp else 40.dp, bottom = if (slim) 72.dp else 110.dp)) {
                                Text(
                                    "${greeting()}, ${Vault.name(this@MainActivity).replaceFirstChar { it.uppercase() }}",
                                    fontSize = 16.sp, color = Color.White.copy(alpha = 0.85f),
                                )
                                Text(
                                    when {
                                        offline -> "Out of reach"
                                        shown.isEmpty() -> "Smooth sailing"
                                        cards.size == 1 -> "1 question for you"
                                        else -> "${cards.size} questions for you"
                                    },
                                    // Smaller on a narrow phone; with large text it wraps and the header grows, clear of the ferry.
                                    fontSize = if (LocalConfiguration.current.screenWidthDp < 400) 26.sp else 32.sp,
                                    fontFamily = Display, fontWeight = FontWeight.Bold, color = Color.White,
                                    lineHeight = 36.sp,
                                )
                                // Always say whether the computer is actually being heard from.
                                val at = updated?.let { DateFormat.getTimeInstance(DateFormat.SHORT).format(Date(it)) }
                                Text(
                                    when {
                                        offline && at != null -> "Offline. Last heard at $at"
                                        offline -> "Offline"
                                        relayMode && at != null -> "Through ferryvps at $at"
                                        at != null -> "Connected at $at"
                                        else -> "Connecting to your computer..."
                                    },
                                    fontSize = 13.sp, color = if (offline) Bad else Color.White.copy(alpha = 0.75f),
                                )
                            }
                            Row(Modifier.align(Alignment.TopEnd).statusBarsPadding().padding(end = 4.dp, top = 4.dp)) {
                                IconButton(onClick = { refresh() }, enabled = !busy) {
                                    Icon(Icons.Filled.Refresh, "Check now", tint = Color.White)
                                }
                                Box {
                                    IconButton(onClick = { menu = true }) { Icon(Icons.Filled.MoreVert, "Menu", tint = Color.White) }
                                    DropdownMenu(menu, { menu = false }) {
                                        DropdownMenuItem({ Text("Stuck: what the fleet could not move") }, { menu = false; screen = Screen.Stuck })
                                        DropdownMenuItem({ Text("Leftover AI allowance") }, { menu = false; screen = Screen.Allowance })
                                        // X25519 needs Android 12; older phones keep the computer-only path.
                                        if (!relayMode && android.os.Build.VERSION.SDK_INT >= 31) DropdownMenuItem(
                                            { Text(if (Signer.ready(this@MainActivity)) "Renew this phone as a signer" else "Make this phone a signer (approve with computers off)") },
                                            { menu = false; makeSigner() },
                                        )
                                        if (!relayMode) DropdownMenuItem({ Text("Add a browser") }, { menu = false; browserOpen = true })
                                        DropdownMenuItem({ Text("Check for a new version") }, { menu = false; updateLater = false; update() })
                                        DropdownMenuItem({ Text("Computer address") }, { menu = false; addressOpen = true })
                                        DropdownMenuItem({ Text("Get help ($SUPPORT)") }, { menu = false; getHelp() })
                                        DropdownMenuItem({ Text("Sign this phone out", color = Bad) }, { menu = false; confirm = true })
                                    }
                                }
                            }
                        }
                    }
                    notice?.let { text -> item { Box(side) { NoticeBox(text) { notice = null } } } }
                    if (offline || error != null) item {
                        Box(side) {
                            ErrorBox(
                                error ?: if (noInternet()) NO_INTERNET
                                else offlineWhy,
                            ) { refresh() }
                        }
                    }
                    if (!notifOn) item {
                        Box(side) {
                            AlertsOff("Notifications are off, so Ferry can't buzz you when a helper asks.") {
                                startActivity(Intent(Settings.ACTION_APP_NOTIFICATION_SETTINGS).putExtra(Settings.EXTRA_APP_PACKAGE, packageName))
                            }
                        }
                    }
                    else if (!backgroundOn) item {
                        Box(side) {
                            AlertsOff("Alerts can come hours late while Ferry is closed. Let it check in the background.") {
                                // Android's own yes/no dialog; the settings list where a phone lacks it.
                                try {
                                    startActivity(Intent(Settings.ACTION_REQUEST_IGNORE_BATTERY_OPTIMIZATIONS, Uri.parse("package:$packageName")))
                                } catch (e: android.content.ActivityNotFoundException) {
                                    startActivity(Intent(Settings.ACTION_IGNORE_BATTERY_OPTIMIZATION_SETTINGS))
                                }
                            }
                        }
                    }
                    if (gap.any && !relayMode) item { Box(side) { GapCard() } }
                    if (shown.isEmpty() && !busy && !offline && error == null && updated != null) item { AllDone() }
                    items(cards, key = { it[0].key }) { Box(side.animateItem()) { ApprovalCard(it) } }
                    // Below the questions: answering comes before updating.
                    if (shown.isNotEmpty()) item {
                        Text(
                            "Approve asks for your fingerprint (or your phone PIN). Send back asks them to change it and try again. " +
                                "Decline says no. Every answer can be undone for 10 seconds. An orange Approve means take care: " +
                                "it shares a secret, spends money, deletes something or reaches outside.",
                            fontSize = 15.sp, color = Body, lineHeight = 21.sp, modifier = side.padding(horizontal = 4.dp),
                        )
                    }
                    // Josh, 15 Dec: "Why do I keep having to relay?" What the fleet could not move, and what unblocks it.
                    item {
                        OutlinedButton(
                            onClick = { screen = Screen.Stuck }, modifier = side.fillMaxWidth().height(52.dp),
                            shape = RoundedCornerShape(16.dp),
                            colors = ButtonDefaults.outlinedButtonColors(contentColor = Color.White),
                            border = androidx.compose.foundation.BorderStroke(1.dp, Color(0xFF2C3E57)),
                        ) { Text("Stuck: what the fleet could not move", fontSize = 16.sp) }
                    }
                    if (history.isNotEmpty()) {
                        item {
                            Text(
                                "YOUR RECENT ANSWERS · TAP ONE TO READ IT AGAIN", fontSize = 12.sp, fontWeight = FontWeight.Bold, color = Muted,
                                letterSpacing = 1.sp, modifier = side.padding(top = 12.dp, start = 4.dp),
                            )
                        }
                        items(history.take(10), key = { "past-${it.at}" }) { Box(side.animateItem()) { PastRow(it) } }
                    }
                    updated?.let {
                        item {
                            Text(
                                "Checked at ${DateFormat.getTimeInstance(DateFormat.SHORT).format(Date(it))}. Pull down to check again.",
                                fontSize = 13.sp, color = Muted, textAlign = TextAlign.Center, modifier = side.fillMaxWidth(),
                            )
                        }
                    }
                }
                // Once the header scrolls away, keep the clock and battery off the cards.
                if (list.firstVisibleItemIndex > 0 || list.firstVisibleItemScrollOffset > 60) {
                    Box(Modifier.fillMaxWidth().windowInsetsTopHeight(WindowInsets.statusBars).background(Navy))
                }
            }
        }
        if (confirm) SignOutDialog { confirm = false }
    }

    @Composable
    private fun UndoBar(item: Item, a: String) {
        val left = remember(item.key, a) { Animatable(1f) }
        LaunchedEffect(item.key, a) { left.animateTo(0f, tween(UNDO_MS.toInt(), easing = LinearEasing)) }
        val colour = if (isApprove(a)) Good else Color.White
        Surface(color = Color(0xFF1B2B40)) {
            Column(Modifier.navigationBarsPadding()) {
                // The bar empties as the time to undo runs out.
                LinearProgressIndicator(
                    progress = { left.value }, modifier = Modifier.fillMaxWidth().height(6.dp),
                    color = colour, trackColor = Color.Transparent,
                )
                Row(
                    Modifier.fillMaxWidth().padding(start = 20.dp, end = 12.dp, top = 10.dp, bottom = 12.dp),
                    verticalAlignment = Alignment.CenterVertically,
                ) {
                    Column(Modifier.weight(1f)) {
                        Text("${done(a)} for ${item.who}", fontSize = 16.sp, fontWeight = FontWeight.SemiBold, color = colour)
                        val secs = kotlin.math.ceil(left.value * UNDO_MS / 1000f).toInt()
                        Text("Sends in $secs s", fontSize = 14.sp, color = Body, maxLines = 1, overflow = TextOverflow.Ellipsis)
                    }
                    Spacer(Modifier.width(8.dp))
                    Button(
                        onClick = { undo() }, modifier = Modifier.height(48.dp),
                        colors = ButtonDefaults.buttonColors(containerColor = Color.White, contentColor = Navy),
                    ) { Text("Undo", fontSize = 16.sp, fontWeight = FontWeight.Bold) }
                }
            }
        }
    }

    @Composable
    private fun AllDone() {
        Column(
            Modifier.fillMaxWidth().padding(horizontal = 32.dp, vertical = 20.dp),
            horizontalAlignment = Alignment.CenterHorizontally,
        ) {
            Text("Nothing needs you right now.", fontSize = 19.sp, fontWeight = FontWeight.SemiBold, color = Color.White, textAlign = TextAlign.Center)
            Spacer(Modifier.height(6.dp))
            Text(
                "Your helpers are at work. Your phone buzzes the moment one of them asks.",
                color = Muted, textAlign = TextAlign.Center, fontSize = 15.sp, lineHeight = 21.sp,
            )
        }
    }

    @Composable
    private fun PastRow(p: Past) {
        var open by remember { mutableStateOf(false) }
        Row(
            Modifier.fillMaxWidth().clip(RoundedCornerShape(12.dp))
                .clickable(onClickLabel = if (open) "Show less" else "Read it again") { open = !open }
                .padding(horizontal = 4.dp, vertical = 4.dp),
            verticalAlignment = Alignment.Top,
        ) {
            Box(Modifier.padding(top = 6.dp).size(8.dp).clip(CircleShape).background(tint(p.who)))
            Spacer(Modifier.width(12.dp))
            Column(Modifier.weight(1f)) {
                Row(verticalAlignment = Alignment.CenterVertically) {
                    Text(
                        "${done(p.answer)} for ${p.who}", fontSize = 14.sp, fontWeight = FontWeight.SemiBold,
                        color = if (isApprove(p.answer)) Good else Body, modifier = Modifier.weight(1f),
                    )
                    Text(
                        if (android.text.format.DateUtils.isToday(p.at)) DateFormat.getTimeInstance(DateFormat.SHORT).format(Date(p.at))
                        else DateFormat.getDateTimeInstance(DateFormat.SHORT, DateFormat.SHORT).format(Date(p.at)),
                        fontSize = 13.sp, color = Muted,
                    )
                }
                Text(
                    p.title, fontSize = 14.sp, color = if (open) Color.White else Muted,
                    maxLines = if (open) Int.MAX_VALUE else 2, overflow = TextOverflow.Ellipsis,
                )
                if (open) {
                    if (p.why.isNotBlank()) Text(p.why, fontSize = 14.sp, color = Body, lineHeight = 20.sp, modifier = Modifier.padding(top = 4.dp))
                    Text(
                        "Answered ${DateFormat.getDateTimeInstance(DateFormat.LONG, DateFormat.SHORT).format(Date(p.at))} on this phone.",
                        fontSize = 13.sp, color = Muted, modifier = Modifier.padding(top = 4.dp),
                    )
                }
            }
        }
    }

    @Composable
    private fun RiskChip(risk: Risk) {
        Surface(color = risk.colour.copy(alpha = 0.16f), shape = RoundedCornerShape(50)) {
            Row(Modifier.padding(horizontal = 12.dp, vertical = 5.dp), verticalAlignment = Alignment.CenterVertically) {
                Icon(risk.icon, null, tint = risk.colour, modifier = Modifier.size(16.dp))
                Spacer(Modifier.width(6.dp))
                Text(risk.label, color = risk.colour, fontSize = 14.sp, fontWeight = FontWeight.SemiBold)
            }
        }
    }

    @Composable
    private fun Labelled(label: String?, text: String, colour: Color) {
        Column {
            label?.let { Text(it.uppercase(), fontSize = 12.sp, letterSpacing = 1.sp, fontWeight = FontWeight.Bold, color = Muted) }
            Text(text, fontSize = 16.sp, color = colour, lineHeight = 23.sp)
        }
    }

    @Composable
    private fun AlertsOff(why: String, turnOn: () -> Unit) {
        Surface(color = Color(0xFF3B2A12), shape = RoundedCornerShape(16.dp), modifier = Modifier.fillMaxWidth()) {
            Row(Modifier.padding(start = 16.dp, end = 8.dp, top = 8.dp, bottom = 8.dp), verticalAlignment = Alignment.CenterVertically) {
                Text(
                    why,
                    Modifier.weight(1f), color = Color.White, fontSize = 15.sp, lineHeight = 20.sp,
                )
                Button(onClick = turnOn) { Text("Turn on") }
            }
        }
    }

    @Composable
    private fun GapCard() {
        Surface(color = Color(0xFF3B2A12), shape = RoundedCornerShape(16.dp), modifier = Modifier.fillMaxWidth()) {
            Column(Modifier.padding(16.dp)) {
                Text(
                    if (gap.keep) "Let this phone approve everything, even project setups and even when your computer is off. " +
                        "Your main computer keeps your signing key so it can finish the setups you approve here."
                    else "This phone's permission to approve needs renewing. One touch, and it is good for 30 days.",
                    color = Color.White, fontSize = 15.sp, lineHeight = 21.sp,
                )
                Spacer(Modifier.height(8.dp))
                Button(onClick = { closeGap() }, enabled = !busy) { Text("Turn on") }
            }
        }
    }

    @Composable
    private fun UpdateCard() {
        // One slim line at the top: seen at once, and it barely moves the questions.
        Surface(color = Color(0xFF1E3A5F), shape = RoundedCornerShape(16.dp), modifier = Modifier.fillMaxWidth()) {
            Row(Modifier.padding(start = 16.dp, end = 6.dp, top = 6.dp, bottom = 6.dp), verticalAlignment = Alignment.CenterVertically) {
                Text(if (updating) "Getting the new version..." else "New version ready (1 minute)", Modifier.weight(1f).padding(vertical = 10.dp), color = Color.White, fontSize = 15.sp)
                if (!updating) {
                    TextButton(onClick = { updateLater = true }) { Text("Later", color = Body) }
                    Button(onClick = { update() }) { Text("Update") }
                }
            }
        }
    }

    @Composable
    private fun ApprovalCard(group: List<Item>) {
        // A group reads as one card: "34 projects ask", "Approve all", the projects a tap away.
        val item = Groups.merged(group)
        val many = group.size > 1
        var open by remember { mutableStateOf(false) }
        val colour = tint(item.project)
        val haptic = LocalHapticFeedback.current
        val press = { a: String -> haptic.performHapticFeedback(HapticFeedbackType.LongPress); answer(group, a) }
        Card(
            Modifier.fillMaxWidth(), shape = RoundedCornerShape(20.dp),
            colors = CardDefaults.cardColors(containerColor = Panel),
            border = androidx.compose.foundation.BorderStroke(1.dp, colour.copy(alpha = 0.35f)),
        ) {
            Row(Modifier.height(IntrinsicSize.Min)) {
                // Each project keeps its own colour, so who is asking shows at a glance.
                Box(Modifier.width(6.dp).fillMaxHeight().background(colour))
                Column(Modifier.padding(18.dp), verticalArrangement = Arrangement.spacedBy(10.dp)) {
                    Row(verticalAlignment = Alignment.CenterVertically) {
                        Box(
                            Modifier.size(32.dp).clip(CircleShape).background(colour),
                            contentAlignment = Alignment.Center,
                        ) { Text(item.who.take(1), fontSize = 16.sp, fontWeight = FontWeight.Bold, color = Navy) }
                        Spacer(Modifier.width(10.dp))
                        Text(if (many) "${item.who} ask the same" else "${item.who} asks", fontSize = 16.sp, fontWeight = FontWeight.SemiBold, color = colour)
                    }
                    Text(item.title, fontSize = 21.sp, fontFamily = Display, fontWeight = FontWeight.Bold, color = Color.White, lineHeight = 27.sp)
                    item.risk?.let { RiskChip(it) }
                    // Always whole: nobody should approve a sentence that stops half-way.
                    item.suggest?.let { Labelled("They suggest", it, Color.White) }
                    if (item.suggest != null) { if (item.reason.isNotBlank()) Labelled("Why", item.reason, Body) }
                    else item.lines.forEach { (label, words) -> Labelled(label, words, if (label == "Ferryman suggests") Color.White else Body) }
                    if (item.details.isNotBlank()) {
                        var more by remember { mutableStateOf(false) }
                        Link(if (more) "Hide the details" else "Details", colour, 16) { more = !more }
                        if (more) Text(item.details, fontSize = 14.sp, color = Body, lineHeight = 20.sp)
                    }
                    if (many) {
                        Link(if (open) "Hide the projects" else "Show the ${item.who}", colour, 16) { open = !open }
                        if (open) Text(group.map { it.who }.distinct().joinToString(", "), fontSize = 15.sp, color = Body, lineHeight = 21.sp)
                    }
                    val (yes, rest) = item.options.partition { isApprove(it) }
                    Spacer(Modifier.height(4.dp))
                    yes.forEach {
                        Button(
                            onClick = { press(it) },
                            modifier = Modifier.fillMaxWidth().height(56.dp), shape = RoundedCornerShape(16.dp),
                            // A risky yes looks different from a harmless one.
                            colors = ButtonDefaults.buttonColors(
                                containerColor = if (item.risk?.strong == true) Color(0xFFB45309) else Color(0xFF15803D),
                                contentColor = Color.White,
                            ),
                        ) {
                            Icon(Icons.Filled.Lock, null, Modifier.size(18.dp))
                            Spacer(Modifier.width(8.dp))
                            Text(if (many) "$it all" else it, fontSize = 18.sp, fontWeight = FontWeight.SemiBold)
                        }
                    }
                    if (rest.isNotEmpty()) {
                        Spacer(Modifier.height(2.dp))
                        // Stacked full width: side by side, three or more squeeze their words out of sight.
                        Column(verticalArrangement = Arrangement.spacedBy(10.dp)) {
                            rest.forEach {
                                OutlinedButton(
                                    onClick = { press(it) },
                                    modifier = Modifier.fillMaxWidth().heightIn(min = 52.dp), shape = RoundedCornerShape(16.dp),
                                    colors = ButtonDefaults.outlinedButtonColors(contentColor = Color.White),
                                    border = androidx.compose.foundation.BorderStroke(1.dp, Color(0xFF3A4A5E)),
                                ) { Text(if (many) "$it all" else it, fontSize = 16.sp) }
                            }
                        }
                    }
                }
            }
        }
    }

    /** What the fleet could not move by itself, and what unblocks it: in the app (Josh, 15 Dec). */
    @Composable
    private fun StuckScreen() {
        BackHandler { screen = Screen.Home }
        var data by remember { mutableStateOf<JSONObject?>(null) }
        var why by remember { mutableStateOf<String?>(null) }
        var tries by remember { mutableIntStateOf(0) }
        LaunchedEffect(tries) {
            why = null
            val t = token ?: run { why = "Open Ferry with your fingerprint to see this."; return@LaunchedEffect }
            Thread {
                val (d, w) = try { Api.stuck(Vault.base(this@MainActivity), t) to null } catch (e: Api.Refused) { null to e.message } catch (e: Exception) { null to (if (noInternet()) NO_INTERNET else Why.of(e)) }
                runOnUiThread { data = d; why = w }
            }.start()
        }
        Column(Modifier.fillMaxSize().safeDrawingPadding().verticalScroll(rememberScrollState())) {
            TextButton(onClick = { screen = Screen.Home }, modifier = Modifier.padding(4.dp)) { Text("< Back", fontSize = 16.sp) }
            Column(Modifier.padding(horizontal = 20.dp, vertical = 4.dp), verticalArrangement = Arrangement.spacedBy(12.dp)) {
                Text("Stuck", fontSize = 28.sp, fontFamily = Display, fontWeight = FontWeight.Bold, color = Color.White)
                Text("What the fleet could not move by itself. Ferryman checks every 5 minutes and fixes what it can.", fontSize = 15.sp, color = Body, lineHeight = 21.sp)
                val d = data
                when {
                    why != null -> ErrorBox(why!!) { tries++ }
                    d == null -> CircularProgressIndicator(Modifier.size(22.dp), strokeWidth = 2.dp)
                    else -> {
                        val all = d.optJSONArray("stuck") ?: JSONArray()
                        val rows = (0 until all.length()).map { all.getJSONObject(it) }.sortedByDescending { it.optBoolean("needs_josh") }
                        if (rows.isEmpty()) Text(d.optString("missing").ifBlank { "Nothing is stuck." }, color = Body, fontSize = 16.sp)
                        val mine = rows.count { it.optBoolean("needs_josh") }
                        if (rows.isNotEmpty()) Text(if (mine == 0) "Nothing here needs you." else if (mine == 1) "1 needs you." else "$mine need you.", color = Color.White, fontSize = 17.sp, fontWeight = FontWeight.SemiBold)
                        rows.forEach { x ->
                            Surface(color = Panel, shape = RoundedCornerShape(14.dp), modifier = Modifier.fillMaxWidth()) {
                                Column(Modifier.padding(14.dp), verticalArrangement = Arrangement.spacedBy(4.dp)) {
                                    Row(verticalAlignment = Alignment.CenterVertically) {
                                        Text(x.optString("project"), Modifier.weight(1f), color = tint(x.optString("project")), fontSize = 15.sp, fontWeight = FontWeight.Bold)
                                        if (x.optBoolean("needs_josh")) Text("Needs you", color = Color(0xFFFBBF24), fontSize = 13.sp, fontWeight = FontWeight.Bold)
                                    }
                                    Text(x.optString("title"), color = Color.White, fontSize = 16.sp, lineHeight = 22.sp)
                                    x.optString("cause").takeIf { it.isNotBlank() }?.let { Text("Why: $it.", color = Body, fontSize = 14.sp, lineHeight = 20.sp) }
                                    x.optString("unblock").takeIf { it.isNotBlank() }?.let { Text("Unblock: $it.", color = Body, fontSize = 14.sp, lineHeight = 20.sp) }
                                }
                            }
                        }
                        OutlinedButton(onClick = { data = null; tries++ }, modifier = Modifier.fillMaxWidth().height(48.dp)) { Text("Check again") }
                    }
                }
                Spacer(Modifier.height(24.dp))
            }
        }
    }

    @Composable
    private fun AllowanceScreen() {
        BackHandler { screen = Screen.Home }
        var data by remember { mutableStateOf<Allowance?>(null) }
        var state by remember { mutableStateOf("loading") } // loading, ready, none, failed
        var why by remember { mutableStateOf("") }
        var tries by remember { mutableIntStateOf(0) }
        LaunchedEffect(tries) {
            state = "loading"
            val t = token ?: return@LaunchedEffect
            Thread {
                val (d, s, w) = try {
                    val a = Api.allowance(Vault.base(this@MainActivity), t)
                    Triple(a, if (a == null) "none" else "ready", "")
                } catch (e: Api.Refused) {
                    Triple(null, "failed", e.message ?: "")
                } catch (e: Exception) {
                    Triple(null, "failed", if (noInternet()) NO_INTERNET else Why.of(e))
                }
                runOnUiThread { data = d; state = s; why = w }
            }.start()
        }
        Column(Modifier.fillMaxSize().safeDrawingPadding().verticalScroll(rememberScrollState())) {
            TextButton(onClick = { screen = Screen.Home }, modifier = Modifier.padding(4.dp)) { Text("< Back to questions", fontSize = 16.sp) }
            Column(Modifier.padding(horizontal = 20.dp), verticalArrangement = Arrangement.spacedBy(14.dp)) {
                Text("Leftover AI allowance", fontSize = 28.sp, fontFamily = Display, fontWeight = FontWeight.Bold, color = Color.White)
                Text(
                    "How much of each weekly AI plan is still unused before it resets. Your computer spends what is left on real work.",
                    fontSize = 15.sp, color = Body, lineHeight = 21.sp,
                )
                when (state) {
                    "loading" -> Row(verticalAlignment = Alignment.CenterVertically) {
                        CircularProgressIndicator(Modifier.size(22.dp), strokeWidth = 2.dp)
                        Spacer(Modifier.width(12.dp))
                        Text("Asking your computer...", color = Body, fontSize = 15.sp)
                    }
                    "none" -> Text(
                        "No reading yet. Your computer takes one every hour; check back soon.",
                        color = Body, fontSize = 16.sp, lineHeight = 22.sp,
                    )
                    "failed" -> ErrorBox(why) { tries++ }
                    else -> data?.let { a ->
                        if (a.burning) Text("Using the rest now on real work.", color = Good, fontSize = 15.sp, fontWeight = FontWeight.SemiBold)
                        if (a.rows.isEmpty()) Text("No AI plans are being watched yet.", color = Body, fontSize = 16.sp)
                        a.rows.forEach { AllowanceCard(it) }
                        if (a.updated.isNotBlank()) Text("Reading taken ${Allowance.local(a.updated)}.", fontSize = 13.sp, color = Muted)
                        OutlinedButton(onClick = { tries++ }, modifier = Modifier.fillMaxWidth().height(48.dp)) { Text("Check again") }
                    }
                }
            }
        }
    }

    @Composable
    private fun AllowanceCard(r: Allowance.Row) {
        val bad = r.status != "ok"
        Surface(color = Panel, shape = RoundedCornerShape(16.dp), modifier = Modifier.fillMaxWidth()) {
            Column(Modifier.padding(16.dp), verticalArrangement = Arrangement.spacedBy(6.dp)) {
                Row(verticalAlignment = Alignment.CenterVertically) {
                    Text(r.name, Modifier.weight(1f), fontSize = 17.sp, fontWeight = FontWeight.SemiBold, color = Color.White)
                    r.left?.let { Text("$it% left", fontSize = 16.sp, fontWeight = FontWeight.Bold, color = Accent) }
                }
                r.usedPct?.let { used ->
                    LinearProgressIndicator(
                        progress = { (used / 100).toFloat().coerceIn(0f, 1f) },
                        modifier = Modifier.fillMaxWidth().height(8.dp).clip(RoundedCornerShape(4.dp)),
                        color = Accent, trackColor = Color(0xFF2C3E57),
                    )
                }
                if (r.resets.isNotBlank()) Text(r.resets, fontSize = 14.sp, color = Body)
                if (bad || r.note.isNotBlank()) {
                    Text(
                        r.note.ifBlank { "Couldn't read this one just now." }, fontSize = 14.sp, lineHeight = 20.sp,
                        color = if (bad) Bad else Muted,
                    )
                }
            }
        }
    }

    // ---------- plumbing ----------

    /** Fingerprint prompt; with a cipher it unlocks the Keystore key, without one it just confirms it's Josh. */
    private fun fingerprint(title: String, subtitle: String?, cipher: Cipher?, then: (Cipher?) -> Unit) {
        val prompt = BiometricPrompt(this, ContextCompat.getMainExecutor(this),
            object : BiometricPrompt.AuthenticationCallback() {
                override fun onAuthenticationSucceeded(result: BiometricPrompt.AuthenticationResult) {
                    lastFingerprint = System.currentTimeMillis()
                    chatAt = lastFingerprint
                    if (cipher == null) then(null) else result.cryptoObject?.cipher?.let(then)
                }

                override fun onAuthenticationError(code: Int, msg: CharSequence) {
                    busy = false
                    val cancelled = code == BiometricPrompt.ERROR_USER_CANCELED ||
                        code == BiometricPrompt.ERROR_NEGATIVE_BUTTON || code == BiometricPrompt.ERROR_CANCELED
                    if (!cancelled) error = when (code) {
                        BiometricPrompt.ERROR_NO_BIOMETRICS, BiometricPrompt.ERROR_NO_DEVICE_CREDENTIAL, BiometricPrompt.ERROR_HW_NOT_PRESENT ->
                            "This phone has no screen lock yet. Add a fingerprint or PIN in Settings, then try again."
                        BiometricPrompt.ERROR_LOCKOUT -> "Too many tries. Wait 30 seconds, then try again."
                        BiometricPrompt.ERROR_LOCKOUT_PERMANENT -> "Too many tries. Unlock your phone with its PIN once, then try again."
                        else -> msg.toString()
                    }
                }
            })
        // A new pairing's key accepts the PIN too (Vault.key), so setting up works on a phone with no fingerprint.
        val pin = cipher == null || !Vault.paired(this) || Vault.pinAllowed(this)
        val info = BiometricPrompt.PromptInfo.Builder()
            .setTitle(title).apply { subtitle?.let { setSubtitle(it) } }
            .apply {
                // The phone's own PIN works when a finger isn't read.
                if (pin) setAllowedAuthenticators(BIOMETRIC_STRONG or DEVICE_CREDENTIAL)
                else setAllowedAuthenticators(BIOMETRIC_STRONG).setNegativeButtonText("Cancel")
            }
            .build()
        if (cipher == null) prompt.authenticate(info) else prompt.authenticate(info, BiometricPrompt.CryptoObject(cipher))
    }

    private fun loadHistory(): List<Past> = try {
        val a = JSONArray(getSharedPreferences("ferry", MODE_PRIVATE).getString("history", "[]"))
        (0 until a.length()).map { a.getJSONObject(it) }
            .map { Past(it.getString("who"), it.getString("title"), it.getString("answer"), it.getLong("at"), it.optString("why")) }
    } catch (e: Exception) {
        emptyList()
    }

    private fun saveHistory(h: List<Past>) {
        val a = JSONArray()
        h.forEach { a.put(JSONObject().put("who", it.who).put("title", it.title).put("answer", it.answer).put("at", it.at).put("why", it.why)) }
        getSharedPreferences("ferry", MODE_PRIVATE).edit().putString("history", a.toString()).apply()
    }

    /** True when the phone itself is offline, so the problem is not the computer. */
    private fun noInternet(): Boolean {
        val cm = getSystemService(android.net.ConnectivityManager::class.java)
        val caps = cm.getNetworkCapabilities(cm.activeNetwork)
        return caps?.hasCapability(android.net.NetworkCapabilities.NET_CAPABILITY_INTERNET) != true
    }

    private fun background(work: () -> Unit) = Thread {
        try {
            work()
        } catch (e: Api.SignedOut) {
            runOnUiThread {
                busy = false
                token = null
                if (Vault.paired(this)) {
                    error = "For your safety Ferry locked itself. Open it with your fingerprint."
                    screen = Screen.Locked
                } else {
                    error = e.message
                }
            }
        } catch (e: java.io.IOException) {
            val why = if (noInternet()) NO_INTERNET else Why.of(e)
            runOnUiThread {
                busy = false
                if (screen == Screen.Home) {
                    offline = true
                    offlineWhy = why
                } else {
                    error = why
                }
            }
        } catch (e: Exception) {
            // Our own messages are written for people; a library's (JSON, Keystore) is not.
            val plain = e is Api.Refused || e.javaClass == RuntimeException::class.java
            runOnUiThread { busy = false; error = e.message.takeIf { plain } ?: "Something went wrong. Try again." }
        }
    }.start()
}
