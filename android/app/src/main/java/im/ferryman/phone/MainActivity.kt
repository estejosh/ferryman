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
import android.webkit.WebView
import android.webkit.WebViewClient
import androidx.activity.SystemBarStyle
import androidx.activity.compose.BackHandler
import androidx.activity.compose.setContent
import androidx.activity.enableEdgeToEdge
import androidx.appcompat.app.AppCompatActivity
import androidx.biometric.BiometricManager.Authenticators.BIOMETRIC_STRONG
import androidx.biometric.BiometricPrompt
import androidx.compose.foundation.background
import androidx.compose.foundation.clickable
import androidx.compose.foundation.layout.*
import androidx.compose.foundation.lazy.LazyColumn
import androidx.compose.foundation.lazy.items
import androidx.compose.foundation.rememberScrollState
import androidx.compose.foundation.shape.CircleShape
import androidx.compose.foundation.shape.RoundedCornerShape
import androidx.compose.foundation.text.KeyboardActions
import androidx.compose.foundation.text.KeyboardOptions
import androidx.compose.ui.text.input.ImeAction
import androidx.compose.foundation.verticalScroll
import androidx.compose.material.icons.Icons
import androidx.compose.material.icons.filled.Check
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
import androidx.compose.ui.text.input.PasswordVisualTransformation
import androidx.compose.ui.text.input.VisualTransformation
import androidx.compose.ui.text.style.TextAlign
import androidx.compose.ui.text.style.TextOverflow
import androidx.compose.ui.unit.dp
import androidx.compose.ui.unit.sp
import androidx.compose.ui.viewinterop.AndroidView
import androidx.core.content.ContextCompat
import kotlinx.coroutines.delay
import org.json.JSONArray
import org.json.JSONObject
import java.text.DateFormat
import java.util.Date
import javax.crypto.Cipher

/** One question waiting for Josh. */
data class Item(val project: String, val id: String, val title: String, val why: String, val options: List<String>) {
    val key get() = "$project/$id"
    val who get() = project.replaceFirstChar { it.uppercase() }
}

/** An answer Josh gave on this phone, kept for "Recent answers". */
data class Past(val who: String, val title: String, val answer: String, val at: Long)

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
private val Muted = Color(0xFF94A3B8)
private val Body = Color(0xFFC7D2E0)
private val Bad = Color(0xFFFCA5A5)

private val FerryColors = darkColorScheme(
    primary = Accent, onPrimary = Color.White, background = Navy, surface = Panel,
    onSurface = Color(0xFFE6EDF5), onBackground = Color(0xFFE6EDF5), surfaceVariant = Color(0xFF1E2A3A),
    surfaceContainer = Panel, surfaceContainerHigh = Color(0xFF1E2A3A),
)

private const val UNDO_MS = 10000L
private const val NO_INTERNET = "Your phone has no internet. Check Wi-Fi or mobile data, then try again."

class MainActivity : AppCompatActivity() {
    private var screen by mutableStateOf<Screen>(Screen.Pair)
    private var token by mutableStateOf<String?>(null)
    private var items by mutableStateOf<List<Item>>(emptyList())
    private var busy by mutableStateOf(false)
    private var error by mutableStateOf<String?>(null)
    private var offline by mutableStateOf(false)
    private var updated by mutableStateOf<Long?>(null)
    private var updateReady by mutableStateOf(false)
    private var updateLater by mutableStateOf(false)
    private var history by mutableStateOf<List<Past>>(emptyList())

    /** An answer shown as sent but held back for UNDO_MS, so a slip can be taken back. */
    private var held by mutableStateOf<Pair<Item, String>?>(null)
    private val main = Handler(Looper.getMainLooper())
    private var lastFingerprint = 0L
    private val send = Runnable { held?.let { (item, answer) -> held = null; deliver(item, answer) } }

    override fun onCreate(savedInstanceState: Bundle?) {
        // Dark app: light status and navigation icons, whatever the phone's theme.
        enableEdgeToEdge(
            statusBarStyle = SystemBarStyle.dark(android.graphics.Color.TRANSPARENT),
            navigationBarStyle = SystemBarStyle.dark(android.graphics.Color.TRANSPARENT),
        )
        super.onCreate(savedInstanceState)
        history = loadHistory()
        ApprovalsWorker.schedule(this)
        screen = if (Vault.paired(this)) Screen.Locked else Screen.Pair
        // Ask for notifications only once the phone is set up (it means nothing before), and
        // before a fingerprint prompt: the permission dialog would cancel one.
        if (!askNotifications()) start()
        background { updateReady = Api.latestVersion(Vault.base(this)) > BuildConfig.VERSION_CODE }
        setContent { MaterialTheme(colorScheme = FerryColors) { App() } }
    }

    override fun onRequestPermissionsResult(code: Int, perms: Array<out String>, results: IntArray) {
        super.onRequestPermissionsResult(code, perms, results)
        start()
    }

    override fun onNewIntent(intent: Intent) {
        super.onNewIntent(intent)
        if (token != null) refresh() else start()
    }

    override fun onStop() {
        super.onStop()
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

    private fun pair(base: String, name: String, password: String) {
        busy = true
        error = null
        background {
            val session = try {
                Api.passwordLogin(base, name.trim(), password)
            } catch (e: Api.SignedOut) {
                throw RuntimeException("That name or password didn't work. Check them and try again.")
            }
            val code = Api.pair(base, session, "${Build.MANUFACTURER} ${Build.MODEL}")
            runOnUiThread {
                fingerprint("Last step: your fingerprint", "From now on your fingerprint opens Ferry", Vault.sealCipher()) { cipher ->
                    Vault.setBase(this, base)
                    Vault.store(this, code, cipher!!)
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
            val unlock = Vault.unlock(this, unlocked!!)
            busy = true
            background {
                val t = Api.login(Vault.base(this), Vault.name(this), Vault.id(this), unlock)
                runOnUiThread {
                    token = t
                    screen = Screen.Home
                    refresh()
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
            runOnUiThread { items = list; busy = false; offline = false; error = null; updated = System.currentTimeMillis() }
        }
    }

    /** Approving asks for the fingerprint every time; other answers don't. Then hold for Undo. */
    private fun answer(item: Item, answer: String) {
        val go = {
            if (held != null) { main.removeCallbacks(send); send.run() }
            held = item to answer
            main.postDelayed(send, UNDO_MS)
        }
        // A fingerprint from the last 30 seconds (opening the app) counts: one touch, not two.
        if (isApprove(answer) && System.currentTimeMillis() - lastFingerprint > 30_000) {
            fingerprint("Approve for ${item.who}?", item.title, null) { go() }
        } else {
            go()
        }
    }

    private fun undo() {
        main.removeCallbacks(send)
        held = null
    }

    private fun deliver(item: Item, answer: String) {
        val t = token ?: return
        background {
            Api.answer(Vault.base(this), t, item.project, item.id, answer)
            runOnUiThread {
                history = (listOf(Past(item.who, item.title, answer, System.currentTimeMillis())) + history).take(20)
                saveHistory(history)
                items = items.filter { it.key != item.key }
                refresh()
            }
        }
    }

    private fun update() {
        if (!packageManager.canRequestPackageInstalls()) {
            // Android asks once whether Ferry may install its own updates.
            startActivity(Intent(Settings.ACTION_MANAGE_UNKNOWN_APP_SOURCES, Uri.parse("package:$packageName")))
            return
        }
        updateLater = true
        background { Updater.check(this) }
    }

    private fun signOut() {
        Vault.forget(this)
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
            if (screen == Screen.Dashboard) {
                DashboardScreen()
            } else {
                // A column of readable width on a tablet or an unfolded phone, not lines a foot long.
                Box(Modifier.fillMaxSize(), contentAlignment = Alignment.TopCenter) {
                    Box(Modifier.widthIn(max = 600.dp).fillMaxSize()) {
                        when (screen) {
                            Screen.Pair -> PairScreen()
                            Screen.Locked -> LockedScreen()
                            else -> HomeScreen()
                        }
                    }
                }
            }
        }
    }

    @Composable
    private fun Logo(size: Int = 64) {
        Box(
            Modifier.size(size.dp).clip(CircleShape).background(Accent),
            contentAlignment = Alignment.Center,
        ) {
            Icon(
                androidx.compose.ui.res.painterResource(R.drawable.ic_notify), "Ferry",
                tint = Color.White, modifier = Modifier.size((size * 0.6).dp),
            )
        }
    }

    @Composable
    private fun ErrorBox(text: String, retry: (() -> Unit)? = null) {
        Card(
            Modifier.fillMaxWidth(), shape = RoundedCornerShape(14.dp),
            colors = CardDefaults.cardColors(containerColor = Color(0xFF3B1D24)),
        ) {
            Column(Modifier.padding(14.dp)) {
                Row(verticalAlignment = Alignment.Top) {
                    Icon(Icons.Filled.Warning, null, tint = Bad)
                    Spacer(Modifier.width(12.dp))
                    Text(text, Modifier.weight(1f), color = Color.White, fontSize = 15.sp)
                }
                // One tap to the app that links the phone to the computer, when it is installed.
                val tailscale = if (text.contains("Tailscale")) packageManager.getLaunchIntentForPackage("com.tailscale.ipn") else null
                if (tailscale != null || retry != null) {
                    Row(Modifier.fillMaxWidth().padding(top = 8.dp), horizontalArrangement = Arrangement.End) {
                        tailscale?.let { TextButton(onClick = { startActivity(it) }) { Text("Open Tailscale") } }
                        retry?.let { Button(onClick = it) { Text("Try again") } }
                    }
                }
            }
        }
    }

    @Composable
    private fun PairScreen() {
        var base by remember { mutableStateOf(Vault.base(this)) }
        var name by remember { mutableStateOf("josh") }
        var password by remember { mutableStateOf("") }
        var show by remember { mutableStateOf(false) }
        var advanced by remember { mutableStateOf(false) }
        Column(
            Modifier.fillMaxSize().safeDrawingPadding().imePadding().verticalScroll(rememberScrollState()).padding(24.dp),
            verticalArrangement = Arrangement.spacedBy(16.dp),
        ) {
            Spacer(Modifier.height(16.dp))
            Logo()
            Text("Welcome to Ferry", fontSize = 32.sp, fontWeight = FontWeight.Bold, color = Color.White)
            Text(
                "Answer your AI helpers' questions from anywhere. Sign in once with the name and password " +
                    "from your Ferry computer; after that, your fingerprint opens it.",
                fontSize = 17.sp, color = Body, lineHeight = 24.sp,
            )
            OutlinedTextField(name, { name = it }, label = { Text("Your name") }, singleLine = true, modifier = Modifier.fillMaxWidth())
            OutlinedTextField(
                password, { password = it }, label = { Text("Your Ferry password") }, singleLine = true,
                visualTransformation = if (show) VisualTransformation.None else PasswordVisualTransformation(),
                keyboardOptions = KeyboardOptions(keyboardType = KeyboardType.Password, imeAction = ImeAction.Go),
                // The keyboard hides the button on small phones, so its Go key sets up too.
                keyboardActions = KeyboardActions(onGo = {
                    if (!busy && password.isNotBlank() && name.isNotBlank()) pair(base.trim().trimEnd('/'), name, password)
                }),
                trailingIcon = { TextButton(onClick = { show = !show }) { Text(if (show) "Hide" else "Show") } },
                modifier = Modifier.fillMaxWidth(),
            )
            if (advanced) {
                OutlinedTextField(
                    base, { base = it }, label = { Text("Computer address") }, singleLine = true,
                    supportingText = { Text("Leave it as it is unless you were given a different one.") },
                    modifier = Modifier.fillMaxWidth(),
                )
            } else {
                Text(
                    "Using another computer? Tap here", color = Accent, fontSize = 14.sp,
                    modifier = Modifier.clickable { advanced = true }.padding(vertical = 4.dp),
                )
            }
            error?.let { ErrorBox(it) }
            Button(
                onClick = { pair(base.trim().trimEnd('/'), name, password) },
                enabled = !busy && password.isNotBlank() && name.isNotBlank(),
                modifier = Modifier.fillMaxWidth().height(58.dp),
                shape = RoundedCornerShape(14.dp),
            ) {
                if (busy) {
                    CircularProgressIndicator(Modifier.size(22.dp), color = Color.White, strokeWidth = 2.dp)
                    Spacer(Modifier.width(12.dp))
                    Text("Setting up...", fontSize = 18.sp)
                } else {
                    Text("Set up this phone", fontSize = 18.sp)
                }
            }
            Text(
                "Next, your phone asks for your fingerprint. Your password is not kept on this phone.",
                fontSize = 14.sp, color = Muted,
            )
        }
    }

    @Composable
    private fun LockedScreen() {
        var confirm by remember { mutableStateOf(false) }
        Column(
            Modifier.fillMaxSize().safeDrawingPadding().padding(24.dp),
            horizontalAlignment = Alignment.CenterHorizontally,
        ) {
            Spacer(Modifier.weight(1f))
            Logo(80)
            Spacer(Modifier.height(20.dp))
            Text("Ferry", fontSize = 34.sp, fontWeight = FontWeight.Bold, color = Color.White)
            Spacer(Modifier.height(6.dp))
            Text("Touch the fingerprint sensor", color = Muted, fontSize = 16.sp)
            Spacer(Modifier.height(4.dp))
            Text("Nothing shows until your fingerprint opens it.", color = Muted, fontSize = 14.sp)
            Spacer(Modifier.weight(1f))
            error?.let { ErrorBox(it); Spacer(Modifier.height(16.dp)) }
            Button(
                onClick = { unlock() }, enabled = !busy,
                modifier = Modifier.fillMaxWidth().height(58.dp), shape = RoundedCornerShape(14.dp),
            ) {
                if (error == null) Icon(Icons.Filled.Lock, null)
                Spacer(Modifier.width(10.dp))
                Text(if (busy) "Opening..." else if (error != null) "Try again" else "Open with fingerprint", fontSize = 18.sp)
            }
            TextButton(onClick = { confirm = true }, modifier = Modifier.padding(top = 8.dp)) {
                Text("Not ${Vault.name(this@MainActivity).replaceFirstChar { it.uppercase() }}? Sign this phone out", color = Muted)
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
        val shown = items.filter { it.key != held?.first?.key }
        Scaffold(
            containerColor = Navy,
            // Below the list, not over it: the answer just given, with a countdown to undo it.
            bottomBar = { held?.let { (item, a) -> UndoBar(item, a) } },
            topBar = {
                Row(
                    Modifier.fillMaxWidth().statusBarsPadding().padding(start = 20.dp, end = 8.dp, top = 8.dp, bottom = 4.dp),
                    verticalAlignment = Alignment.CenterVertically,
                ) {
                    Column(Modifier.weight(1f)) {
                        Text("Ferry", fontSize = 28.sp, fontWeight = FontWeight.Bold, color = Color.White)
                        Text(
                            when {
                                offline -> "Offline"
                                shown.isEmpty() -> "All caught up"
                                shown.size == 1 -> "1 question needs your answer"
                                else -> "${shown.size} questions need your answer"
                            },
                            fontSize = 14.sp, color = if (offline) Bad else Muted,
                        )
                    }
                    IconButton(onClick = { refresh() }, enabled = !busy) { Icon(Icons.Filled.Refresh, "Check now", tint = Color.White) }
                    Box {
                        IconButton(onClick = { menu = true }) { Icon(Icons.Filled.MoreVert, "Menu", tint = Color.White) }
                        DropdownMenu(menu, { menu = false }) {
                            DropdownMenuItem({ Text("See all projects") }, { menu = false; screen = Screen.Dashboard })
                            DropdownMenuItem({ Text("Check for a new version") }, { menu = false; updateLater = false; update() })
                            DropdownMenuItem({ Text("Sign this phone out", color = Bad) }, { menu = false; confirm = true })
                        }
                    }
                }
            },
        ) { pad ->
            PullToRefreshBox(
                isRefreshing = busy && held == null, onRefresh = { refresh() },
                modifier = Modifier.fillMaxSize().padding(pad),
            ) {
                LazyColumn(
                    Modifier.fillMaxSize(),
                    contentPadding = PaddingValues(start = 16.dp, end = 16.dp, top = 8.dp, bottom = 96.dp),
                    verticalArrangement = Arrangement.spacedBy(12.dp),
                ) {
                    if (offline || error != null) item {
                        ErrorBox(
                            error ?: if (noInternet()) NO_INTERNET else "Can't reach your Ferry computer, so this list may be out of date.\n1. Is the computer switched on?\n" +
                                "2. On this phone, open the Tailscale app (it links your phone to your computer) and switch it on.",
                        ) { refresh() }
                    }
                    if (updateReady && !updateLater) item { UpdateCard() }
                    if (shown.isEmpty() && !busy) item { AllDone() }
                    // How the projects are doing lives on the full dashboard; make it findable.
                    item {
                        OutlinedButton(
                            onClick = { screen = Screen.Dashboard }, modifier = Modifier.fillMaxWidth().height(52.dp),
                            shape = RoundedCornerShape(14.dp),
                            colors = ButtonDefaults.outlinedButtonColors(contentColor = Color.White),
                        ) { Text("See how your projects are doing", fontSize = 16.sp) }
                    }
                    items(shown, key = { it.key }) { ApprovalCard(it) }
                    if (shown.isNotEmpty()) item {
                        Text(
                            "Approve asks for your fingerprint. Send back asks them to change it and try again. " +
                                "Decline says no. Every answer can be undone for 10 seconds.",
                            fontSize = 15.sp, color = Body, lineHeight = 21.sp, modifier = Modifier.padding(horizontal = 4.dp),
                        )
                    }
                    if (history.isNotEmpty()) {
                        item {
                            Text(
                                "Your recent answers", fontSize = 15.sp, fontWeight = FontWeight.SemiBold, color = Muted,
                                modifier = Modifier.padding(top = 16.dp, start = 4.dp),
                            )
                        }
                        items(history.take(10), key = { "past-${it.at}" }) { PastRow(it) }
                    }
                    updated?.let {
                        item {
                            Text(
                                "Checked at ${DateFormat.getTimeInstance(DateFormat.SHORT).format(Date(it))}. Pull down to check again.",
                                fontSize = 13.sp, color = Muted, textAlign = TextAlign.Center, modifier = Modifier.fillMaxWidth(),
                            )
                        }
                    }
                }
            }
        }
        if (confirm) SignOutDialog { confirm = false }
    }

    @Composable
    private fun UndoBar(item: Item, a: String) {
        var left by remember(item.key, a) { mutableIntStateOf((UNDO_MS / 1000).toInt()) }
        LaunchedEffect(item.key, a) { while (left > 0) { delay(1000); left-- } }
        Surface(color = Color(0xFF243246)) {
            Row(
                Modifier.fillMaxWidth().navigationBarsPadding().padding(start = 20.dp, end = 12.dp, top = 12.dp, bottom = 12.dp),
                verticalAlignment = Alignment.CenterVertically,
            ) {
                Column(Modifier.weight(1f)) {
                    Text("${done(a)} for ${item.who}", fontSize = 16.sp, fontWeight = FontWeight.SemiBold,
                        color = if (isApprove(a)) Good else Color.White)
                    Text(item.title, fontSize = 14.sp, color = Body, maxLines = 1, overflow = TextOverflow.Ellipsis)
                }
                Spacer(Modifier.width(8.dp))
                OutlinedButton(onClick = { undo() }, modifier = Modifier.height(48.dp)) {
                    Text("Undo ($left)", fontSize = 16.sp)
                }
            }
        }
    }

    @Composable
    private fun AllDone() {
        Column(
            Modifier.fillMaxWidth().padding(vertical = 48.dp),
            horizontalAlignment = Alignment.CenterHorizontally,
        ) {
            Box(
                Modifier.size(88.dp).clip(CircleShape).background(Good.copy(alpha = 0.15f)),
                contentAlignment = Alignment.Center,
            ) { Icon(Icons.Filled.Check, null, tint = Good, modifier = Modifier.size(48.dp)) }
            Spacer(Modifier.height(16.dp))
            Text("All caught up", fontSize = 22.sp, fontWeight = FontWeight.SemiBold, color = Color.White)
            Spacer(Modifier.height(6.dp))
            Text(
                "Nothing needs your answer. Your phone will buzz when something does.",
                color = Muted, textAlign = TextAlign.Center, fontSize = 15.sp,
            )
        }
    }

    @Composable
    private fun PastRow(p: Past) {
        Column(Modifier.fillMaxWidth().padding(horizontal = 4.dp, vertical = 4.dp)) {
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
            Text(p.title, fontSize = 14.sp, color = Muted, maxLines = 2, overflow = TextOverflow.Ellipsis)
        }
    }

    @Composable
    private fun UpdateCard() {
        // One slim line at the top: seen at once, and it barely moves the questions.
        Surface(color = Color(0xFF1E3A5F), shape = RoundedCornerShape(14.dp), modifier = Modifier.fillMaxWidth()) {
            Row(Modifier.padding(start = 16.dp, end = 6.dp, top = 6.dp, bottom = 6.dp), verticalAlignment = Alignment.CenterVertically) {
                Text("A newer Ferry is ready (1 minute, you stay signed in)", Modifier.weight(1f), color = Color.White, fontSize = 15.sp)
                TextButton(onClick = { updateLater = true }) { Text("Later", color = Body) }
                Button(onClick = { update() }) { Text("Update") }
            }
        }
    }

    @Composable
    private fun ApprovalCard(item: Item) {
        Card(
            Modifier.fillMaxWidth(), shape = RoundedCornerShape(18.dp),
            colors = CardDefaults.cardColors(containerColor = Panel),
        ) {
            Column(Modifier.padding(18.dp), verticalArrangement = Arrangement.spacedBy(10.dp)) {
                Row(verticalAlignment = Alignment.CenterVertically) {
                    Box(
                        Modifier.size(28.dp).clip(CircleShape).background(Accent.copy(alpha = 0.2f)),
                        contentAlignment = Alignment.Center,
                    ) { Text(item.who.take(1), fontSize = 14.sp, fontWeight = FontWeight.Bold, color = Accent) }
                    Spacer(Modifier.width(10.dp))
                    Text("${item.who} asks", fontSize = 16.sp, fontWeight = FontWeight.SemiBold, color = Accent)
                }
                Text(item.title, fontSize = 20.sp, fontWeight = FontWeight.SemiBold, color = Color.White, lineHeight = 26.sp)
                if (item.why.isNotBlank()) {
                    // Always whole: nobody should approve a sentence that stops half-way.
                    Text(item.why, fontSize = 16.sp, color = Body, lineHeight = 23.sp)
                }
                val (yes, rest) = item.options.partition { isApprove(it) }
                Spacer(Modifier.height(4.dp))
                yes.forEach {
                    Button(
                        onClick = { answer(item, it) },
                        modifier = Modifier.fillMaxWidth().height(56.dp), shape = RoundedCornerShape(14.dp),
                        colors = ButtonDefaults.buttonColors(containerColor = Color(0xFF16A34A), contentColor = Color.White),
                    ) {
                        Icon(Icons.Filled.Lock, null, Modifier.size(18.dp))
                        Spacer(Modifier.width(8.dp))
                        Text(it, fontSize = 18.sp, fontWeight = FontWeight.SemiBold)
                    }
                }
                if (rest.isNotEmpty()) {
                    Spacer(Modifier.height(4.dp))
                    Row(horizontalArrangement = Arrangement.spacedBy(10.dp)) {
                        rest.forEach {
                            OutlinedButton(
                                onClick = { answer(item, it) },
                                modifier = Modifier.weight(1f).height(52.dp), shape = RoundedCornerShape(14.dp),
                                colors = ButtonDefaults.outlinedButtonColors(contentColor = Color.White),
                                border = androidx.compose.foundation.BorderStroke(1.dp, Color(0xFF3A4A5E)),
                            ) { Text(it, fontSize = 16.sp) }
                        }
                    }
                }
            }
        }
    }

    @Composable
    private fun DashboardScreen() {
        BackHandler { screen = Screen.Home }
        Column(Modifier.fillMaxSize().safeDrawingPadding()) {
            Row(Modifier.fillMaxWidth().padding(4.dp), verticalAlignment = Alignment.CenterVertically) {
                TextButton(onClick = { screen = Screen.Home }) { Text("< Back to questions", fontSize = 16.sp) }
            }
            val t = token
            AndroidView(
                factory = { ctx ->
                    WebView(ctx).apply {
                        setBackgroundColor(android.graphics.Color.parseColor("#0B1320"))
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

    /** Fingerprint prompt; with a cipher it unlocks the Keystore key, without one it just confirms it's Josh. */
    private fun fingerprint(title: String, subtitle: String?, cipher: Cipher?, then: (Cipher?) -> Unit) {
        val prompt = BiometricPrompt(this, ContextCompat.getMainExecutor(this),
            object : BiometricPrompt.AuthenticationCallback() {
                override fun onAuthenticationSucceeded(result: BiometricPrompt.AuthenticationResult) {
                    lastFingerprint = System.currentTimeMillis()
                    if (cipher == null) then(null) else result.cryptoObject?.cipher?.let(then)
                }

                override fun onAuthenticationError(code: Int, msg: CharSequence) {
                    busy = false
                    val cancelled = code == BiometricPrompt.ERROR_USER_CANCELED ||
                        code == BiometricPrompt.ERROR_NEGATIVE_BUTTON || code == BiometricPrompt.ERROR_CANCELED
                    if (!cancelled) error = msg.toString()
                }
            })
        val info = BiometricPrompt.PromptInfo.Builder()
            .setTitle(title).apply { subtitle?.let { setSubtitle(it) } }
            .setAllowedAuthenticators(BIOMETRIC_STRONG)
            .setNegativeButtonText("Cancel")
            .build()
        if (cipher == null) prompt.authenticate(info) else prompt.authenticate(info, BiometricPrompt.CryptoObject(cipher))
    }

    private fun loadHistory(): List<Past> = try {
        val a = JSONArray(getSharedPreferences("ferry", MODE_PRIVATE).getString("history", "[]"))
        (0 until a.length()).map { a.getJSONObject(it) }
            .map { Past(it.getString("who"), it.getString("title"), it.getString("answer"), it.getLong("at")) }
    } catch (e: Exception) {
        emptyList()
    }

    private fun saveHistory(h: List<Past>) {
        val a = JSONArray()
        h.forEach { a.put(JSONObject().put("who", it.who).put("title", it.title).put("answer", it.answer).put("at", it.at)) }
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
            runOnUiThread {
                busy = false
                if (screen == Screen.Home) {
                    offline = true
                } else {
                    error = if (noInternet()) NO_INTERNET else "Can't reach your Ferry computer.\n1. Is the computer switched on?\n2. On this phone, open the " +
                        "Tailscale app (it links your phone to your computer) and switch it on.\nThen tap Try again."
                }
            }
        } catch (e: Exception) {
            runOnUiThread { busy = false; error = e.message ?: "Something went wrong. Try again." }
        }
    }.start()
}
