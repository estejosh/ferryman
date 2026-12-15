package im.ferryman.phone

import android.os.Handler
import android.os.Looper
import androidx.activity.compose.BackHandler
import androidx.compose.foundation.Canvas
import androidx.compose.foundation.background
import androidx.compose.foundation.border
import androidx.compose.foundation.clickable
import androidx.compose.foundation.gestures.awaitEachGesture
import androidx.compose.foundation.gestures.awaitFirstDown
import androidx.compose.foundation.gestures.awaitLongPressOrCancellation
import androidx.compose.foundation.gestures.scrollBy
import androidx.compose.foundation.layout.*
import androidx.compose.foundation.lazy.LazyColumn
import androidx.compose.foundation.lazy.LazyListState
import androidx.compose.foundation.lazy.itemsIndexed
import androidx.compose.foundation.pager.HorizontalPager
import androidx.compose.foundation.pager.rememberPagerState
import androidx.compose.foundation.rememberScrollState
import androidx.compose.foundation.shape.CircleShape
import androidx.compose.foundation.shape.RoundedCornerShape
import androidx.compose.foundation.verticalScroll
import androidx.compose.material.icons.Icons
import androidx.compose.material.icons.automirrored.filled.ArrowBack
import androidx.compose.material.icons.filled.ArrowDropDown
import androidx.compose.material.icons.filled.Check
import androidx.compose.material.icons.filled.Close
import androidx.compose.material.icons.filled.MoreVert
import androidx.compose.material.icons.filled.Search
import androidx.compose.material3.*
import androidx.compose.material3.pulltorefresh.PullToRefreshBox
import androidx.compose.runtime.snapshots.Snapshot
import androidx.compose.runtime.*
import androidx.compose.ui.Alignment
import androidx.compose.ui.Modifier
import androidx.compose.ui.draw.alpha
import androidx.compose.ui.draw.clip
import androidx.compose.ui.draw.drawWithContent
import androidx.compose.ui.draw.shadow
import androidx.compose.ui.focus.FocusRequester
import androidx.compose.ui.focus.focusRequester
import androidx.compose.ui.geometry.Offset
import androidx.compose.ui.geometry.Size
import androidx.compose.ui.graphics.Color
import androidx.compose.ui.graphics.StrokeCap
import androidx.compose.ui.graphics.StrokeJoin
import androidx.compose.ui.graphics.drawscope.Stroke
import androidx.compose.ui.graphics.drawscope.scale
import androidx.compose.ui.graphics.vector.PathParser
import androidx.compose.ui.hapticfeedback.HapticFeedbackType
import androidx.compose.ui.input.pointer.PointerEventPass
import androidx.compose.ui.input.pointer.pointerInput
import androidx.compose.ui.platform.LocalDensity
import androidx.compose.ui.platform.LocalHapticFeedback
import androidx.compose.ui.semantics.heading
import androidx.compose.ui.semantics.semantics
import androidx.compose.ui.text.font.FontWeight
import androidx.compose.ui.text.style.TextAlign
import androidx.compose.ui.text.style.TextOverflow
import androidx.compose.ui.unit.IntOffset
import androidx.compose.ui.unit.dp
import androidx.compose.ui.unit.sp
import kotlinx.coroutines.delay
import kotlinx.coroutines.launch
import java.text.DateFormat
import java.util.Date
import java.util.concurrent.Executors
import kotlin.math.abs
import kotlin.math.roundToInt

/**
 * The board on this phone: shown from the phone's own copy at once, then brought up to date.
 * Uses the app's own signed-in session (fingerprint), never a web page.
 */
class BoardModel(
    private val store: BoardStore,
    private val base: () -> String,
    private val token: () -> String?,
    /** Plain words for a failed connection. */
    private val why: (Exception) -> String,
    /** The computer wants a fresh fingerprint. */
    private val lock: () -> Unit,
) {
    var board by mutableStateOf<Board?>(null); private set
    var busy by mutableStateOf(false); private set
    /** Why the computer can't be reached; null while it can. */
    var away by mutableStateOf<String?>(null); private set
    /** The computer answers again, but only a fingerprint can sign in to it. */
    var needsFinger by mutableStateOf(false); private set
    var heard by mutableLongStateOf(0L); private set
    /** Moves the computer has not had yet. */
    var waiting by mutableIntStateOf(0); private set
    /** The computer said no to something, in its words. */
    var refused by mutableStateOf<String?>(null)
    private val undo = ArrayDeque<Change>()

    private val worker = Executors.newSingleThreadExecutor()
    private val main = Handler(Looper.getMainLooper())

    fun sync() {
        busy = true
        worker.execute {
            if (board == null) store.last()?.let { last ->
                main.post { if (board == null) { board = last.with(store.changes()); heard = store.lastAt(); waiting = store.changes().size } }
            }
            val t = token()
            try {
                if (t == null) {
                    val back = Api.answers(base())
                    main.post { needsFinger = back; away = "Your home computer isn't reachable right now."; busy = false }
                    return@execute
                }
                val fresh = store.sync({ Api.board(base(), t) }, { Api.saveOrder(base(), t, it) })
                main.post {
                    // A move made while this ran stays on screen.
                    board = fresh.with(store.changes()); waiting = store.changes().size
                    heard = System.currentTimeMillis(); away = null; needsFinger = false; busy = false
                }
            } catch (e: Api.SignedOut) {
                main.post { busy = false; lock() }
            } catch (e: Api.Refused) {
                main.post {
                    busy = false; waiting = store.changes().size
                    if (e.code in 400..499) {
                        refused = e.message
                        store.last()?.let { board = it.with(store.changes()) }
                    } else away = e.message
                }
            } catch (e: Exception) {
                val said = why(e)
                main.post { busy = false; away = said; waiting = store.changes().size }
            }
        }
    }

    /** Moves kept on the phone go as soon as the app next reaches the computer. */
    fun sendKept() { if (store.changes().isNotEmpty()) sync() }

    private fun apply(c: Change) {
        store.add(c)
        board = board?.with(listOf(c))
        waiting = store.changes().size
        sync()
    }

    /** True when it changed anything. */
    fun change(c: Change): Boolean {
        val b = board ?: return false
        if (b.with(listOf(c)).order == b.order) return false
        undo.addLast(if (c is Change.Move) b.whereIs(c.id) else Change.Whole(b.order))
        apply(c)
        return true
    }

    fun undo() { undo.removeLastOrNull()?.let { apply(it) } }

    fun forget() { store.forget(); undo.clear(); board = null; waiting = 0; away = null; heard = 0 }
}

/** What a card asks for, one plain word and a simple 24x24 line icon: the same set as the web board. */
private val KINDS = linkedMapOf(
    "try" to ("Try it" to "M8 5v14l11-7z"),
    "key" to ("Give a key" to "M14 10a4 4 0 1 0-4 4l-6 6v-3h3v-3h3l1-1"),
    "approve" to ("Approve" to "M5 12l5 5L20 7"),
    "money" to ("Spend" to "M12 3v18M16 7h-5a2.5 2.5 0 0 0 0 5h2a2.5 2.5 0 0 1 0 5H8"),
    "legal" to ("Legal OK" to "M12 4v16M5 8h14M5 8l-3 7h6zM19 8l-3 7h6zM8 20h8"),
    "sign" to ("Sign off" to "M3 21h18M5 17l11-11 3 3-11 11H5z"),
    "server" to ("Server" to "M4 4h16v6H4zM4 14h16v6H4zM8 7h.01M8 17h.01"),
    "decide" to ("Decide" to "M12 21v-7M12 14L6 8M12 14l6-6M4 4h4M16 4h4"),
    "review" to ("Check it" to "M2 12s4-7 10-7 10 7 10 7-4 7-10 7S2 12 2 12zM12 9a3 3 0 1 0 0 6 3 3 0 0 0 0-6z"),
    "setup" to ("Set up" to "M3 6h6l2 2h10v12H3z"),
    "write" to ("Write" to "M5 6h14M5 11h14M5 16h9"),
    "fix" to ("Fix" to "M12 3l10 18H2zM12 10v4M12 17v.5"),
    "build" to ("Build" to "M12 3l8 4v10l-8 4-8-4V7zM12 21V11M4 7l8 4 8-4"),
    "law" to ("Private" to "M6 11h12v10H6zM8 11V7a4 4 0 0 1 8 0v4"),
)
/** Small print that still reads without glasses. */
private val Soft = Color(0xFFB4C1D3)

private fun kindOf(k: String) = KINDS[k] ?: KINDS.getValue("build")

private val EMPTY = mapOf(
    "Waiting on you" to "Nothing needs you right now.", "Doing" to "Nothing in progress.",
    "Next" to "Nothing lined up.", "Ideas" to "No ideas yet.", "Done" to "Nothing finished yet.",
)
private val Line = Color(0xFF2C3E57)

private fun colour(c: BoardCard) = try { Color(android.graphics.Color.parseColor(c.color)) } catch (e: Exception) { Muted }

/** One line of a column: a card, or the button that unfolds a project's other ideas. */
private sealed interface Row {
    val key: String
    data class Card(val id: String) : Row { override val key get() = id }
    data class More(val project: String, val name: String, val n: Int) : Row { override val key get() = "more\u0000$project" }
}

/** A card in the air: which, over which column and line, and where the finger is. */
private class Drag(val id: String, val fromPage: Int, val fromAt: Int, val start: Offset, val grab: Offset, val width: Int) {
    var page by mutableIntStateOf(fromPage)
    var at by mutableIntStateOf(fromAt)
    var finger by mutableStateOf(start)
}

@OptIn(ExperimentalMaterial3Api::class)
@Composable
fun BoardScreen(m: BoardModel, back: (() -> Unit)?, openWithFinger: () -> Unit, hintSeen: Boolean, sawHint: () -> Unit) {
    val scope = rememberCoroutineScope()
    val haptic = LocalHapticFeedback.current
    val density = LocalDensity.current
    val snack = remember { SnackbarHostState() }
    var search by remember { mutableStateOf<String?>(null) } // null: closed
    var kind by remember { mutableStateOf<String?>(null) }
    var topic by remember { mutableStateOf<String?>(null) }
    var showAi by remember { mutableStateOf(false) }
    var hint by remember { mutableStateOf(!hintSeen) }
    var open by remember { mutableStateOf<String?>(null) }
    val unfolded = remember { mutableStateListOf<String>() }
    var drag by remember { mutableStateOf<Drag?>(null) }

    LaunchedEffect(Unit) {
        // While it's open and the computer is away, try again by itself.
        while (true) {
            if (drag == null) m.sync()
            do { delay(30_000) } while (m.away == null)
        }
    }
    LaunchedEffect(m.refused) { m.refused?.let { snack.showSnackbar(it); m.refused = null } }
    BackHandler(search != null || back != null) { if (search != null) search = null else back?.invoke() }

    val board = m.board
    val columns = board?.order?.keys?.toList().orEmpty()
    val pager = rememberPagerState { columns.size }
    val lists = remember { List(8) { LazyListState() } }
    val filtered = kind != null || topic != null || !search.isNullOrBlank()

    fun shows(c: BoardCard) = (kind == null || c.kind == kind) && (topic == null || c.topic == topic) &&
        search.orEmpty().trim().let { q -> q.isEmpty() || "${c.project} ${c.title} ${c.says}".contains(q, true) }

    /** The lines of a column. Ideas shows each project's first two; the card in the air sits where it would land. */
    fun rows(page: Int): List<Row> {
        val b = board ?: return emptyList()
        val col = columns.getOrNull(page) ?: return emptyList()
        val d = drag
        val cards = b.order[col].orEmpty().filter { it != d?.id }.mapNotNull { b.cards[it] }.filter(::shows)
        val fold = col == "Ideas" && search.isNullOrBlank()
        val out = mutableListOf<Row>()
        val byProject = cards.groupBy { it.project }
        val seen = mutableMapOf<String, Int>()
        for (c in cards) {
            val n = (seen[c.project] ?: 0) + 1
            seen[c.project] = n
            if (!fold || c.project in unfolded || n <= 2) out += Row.Card(c.id)
            if (fold && n == 2 && c.project !in unfolded) {
                val more = byProject.getValue(c.project).size - 2
                if (more > 0) out += Row.More(c.project, c.name, more)
            }
        }
        if (d != null && d.page == page) out.add(d.at.coerceIn(0, out.size), Row.Card(d.id))
        return out
    }

    fun said(text: String) = scope.launch {
        snack.currentSnackbarData?.dismiss()
        val kept = if (m.away != null) " Kept on this phone until your computer is back." else ""
        if (snack.showSnackbar(text + kept, "Undo", duration = SnackbarDuration.Long) == SnackbarResult.ActionPerformed) m.undo()
    }

    fun move(id: String, col: String, above: String?, below: String?) {
        val name = board?.cards?.get(id)?.name ?: return
        val from = board.column(id)
        if (m.change(Change.Move(id, col, above, below))) {
            val at = m.board?.order?.get(col).orEmpty().indexOf(id) + 1
            said(if (col == from) "$name is now number $at in $col." else "$name moved to $col, number $at.")
        }
    }

    fun toTop(id: String, col: String) = move(id, col, null, board?.order?.get(col)?.firstOrNull { it != id })

    fun drop() {
        val d = drag ?: return
        val line = rows(d.page)
        val at = line.indexOfFirst { it.key == d.id }
        drag = null
        // Let go mid-turn: show the column the card landed in, not the one the page was heading for.
        scope.launch { pager.animateScrollToPage(d.page) }
        if (hint) { hint = false; sawHint() }
        if (d.page == d.fromPage && d.at == d.fromAt) return
        move(
            d.id, columns[d.page],
            line.take(at).filterIsInstance<Row.Card>().lastOrNull()?.id,
            line.drop(at + 1).filterIsInstance<Row.Card>().firstOrNull()?.id,
        )
    }

    /** The card under [p] (in the columns' own space), as its line number, when there is one. */
    fun pick(p: Offset) {
        val page = pager.currentPage
        val info = lists[page].layoutInfo
        val hit = info.visibleItemsInfo.firstOrNull {
            val top = it.offset + info.beforeContentPadding
            p.y >= top && p.y <= top + it.size
        } ?: return
        val row = rows(page).getOrNull(hit.index) as? Row.Card ?: return
        val side = with(density) { 12.dp.toPx() }
        haptic.performHapticFeedback(HapticFeedbackType.LongPress)
        drag = Drag(
            row.id, page, hit.index, p,
            Offset(p.x - side, p.y - hit.offset - info.beforeContentPadding), info.viewportSize.width - (2 * side).roundToInt(),
        )
    }
    // Lambdas, not ::pick: references to one local function are all equal, so the first (with no
    // board yet) would be kept for good.
    val pickNow by rememberUpdatedState { p: Offset -> pick(p) }
    val dropNow by rememberUpdatedState { drop() }

    // While a card is in the air, once a frame: scroll near the top and bottom, turn the page
    // at the sides, and open a gap where the card would land.
    LaunchedEffect(drag) {
        val d = drag ?: return@LaunchedEffect
        var edgeSince = 0L
        val edge = with(density) { 36.dp.toPx() }
        val reach = with(density) { 72.dp.toPx() }
        while (true) {
            withFrameNanos { }
            val list = lists[pager.currentPage]
            val info = list.layoutInfo
            val (w, h) = info.viewportSize.width.toFloat() to info.viewportSize.height.toFloat()
            if (w == 0f) continue
            val (x, y) = d.finger
            // Turn the page: the finger rests at a side, having been moved there on purpose.
            val turn = if (abs(x - d.start.x) < edge) 0 else if (x < edge) -1 else if (x > w - edge) 1 else 0
            if (turn == 0 || pager.currentPage + turn !in columns.indices) edgeSince = 0L
            else if (edgeSince == 0L) edgeSince = System.currentTimeMillis()
            else if (System.currentTimeMillis() - edgeSince > 350) {
                pager.animateScrollToPage(pager.currentPage + turn)
                haptic.performHapticFeedback(HapticFeedbackType.TextHandleMove)
                edgeSince = System.currentTimeMillis() + 700 // a longer rest before the next one
                continue
            }
            if (y < reach) list.scrollBy((y - reach) / 6) else if (y > h - reach) list.scrollBy((y - (h - reach)) / 6)

            val seen = list.layoutInfo.visibleItemsInfo
            val pad = info.beforeContentPadding
            val over = seen.firstOrNull { y < it.offset + pad + it.size } ?: seen.lastOrNull()
            val mid = over?.let { it.offset + pad + it.size / 2 } ?: 0
            val was = d.at
            if (d.page != pager.currentPage) {
                d.page = pager.currentPage
                d.at = over?.let { if (y > mid) it.index + 1 else it.index } ?: 0
            } else if (over != null && ((over.index > d.at && y > mid) || (over.index < d.at && y < mid))) {
                d.at = over.index
                // The list holds on to its first line; without this it would scroll along with the card.
                val first = list.firstVisibleItemIndex
                if (was == first || d.at == first) list.requestScrollToItem(first, list.firstVisibleItemScrollOffset)
            }
        }
    }

    // In a tab the bottom bar already keeps clear of the navigation bar.
    Box(Modifier.fillMaxSize().then(if (back == null) Modifier.statusBarsPadding().imePadding() else Modifier.safeDrawingPadding()), contentAlignment = Alignment.TopCenter) {
        Column(Modifier.widthIn(max = 600.dp).fillMaxSize()) {
            Header(
                search = search, onType = { search = it }, onBack = back,
                onSearch = { search = if (search == null) "" else null },
                showAi = showAi, onShowAi = { showAi = !showAi },
                onAi = { if (board != null && m.change(board.aiOrder())) said("Now in the AI's order.") else scope.launch { snack.showSnackbar("It is already in the AI's order.") } },
                onCheck = { m.sync() },
            )
            if (board != null && board.cards.isNotEmpty()) {
                val have = board.cards.values
                Row(
                    Modifier.fillMaxWidth().padding(horizontal = 12.dp, vertical = 4.dp),
                    horizontalArrangement = Arrangement.spacedBy(8.dp), verticalAlignment = Alignment.CenterVertically,
                ) {
                    val kinds = KINDS.filterKeys { k -> have.any { it.kind == k } }
                    Filter("Every kind", kind, kinds.mapValues { it.value.first }, { it?.let { k -> KindIcon(k, 18) } }, Modifier.weight(1f)) { kind = it }
                    Filter("All topics", topic, have.map { it.topic }.filter { it.isNotBlank() }.distinct().associateWith { it }, {}, Modifier.weight(1f)) { topic = it }
                }
                ScrollableTabRow(
                    pager.currentPage.coerceIn(columns.indices), edgePadding = 8.dp, containerColor = Color.Transparent,
                    contentColor = Color.White, divider = { HorizontalDivider(color = Line) },
                ) {
                    columns.forEachIndexed { n, col ->
                        val on = pager.currentPage == n
                        val count = board.order[col].orEmpty().count { id -> board.cards[id]?.let(::shows) == true }
                        Tab(on, { scope.launch { pager.animateScrollToPage(n) } }, Modifier.height(48.dp)) {
                            Text(
                                "$col  $count", fontSize = 15.sp, maxLines = 1, color = if (on) Color.White else Soft,
                                fontWeight = if (on) FontWeight.Bold else FontWeight.Normal, modifier = Modifier.padding(horizontal = 12.dp),
                            )
                        }
                    }
                }
            }
            if (m.away != null) Away(m, openWithFinger)
            when {
                board == null -> Box(Modifier.fillMaxSize().padding(24.dp), contentAlignment = Alignment.Center) {
                    if (m.away == null) CircularProgressIndicator()
                    else Text("Your board shows here once Ferry has reached your computer.", color = Body, fontSize = 16.sp, textAlign = TextAlign.Center)
                }
                board.cards.isEmpty() -> Text(board.missing.ifBlank { "No milestones yet." }, Modifier.padding(24.dp), color = Body, fontSize = 16.sp)
                else -> {
                    if (hint) Text(
                        "Top matters most. Hold a card to drag it, or tap it to read more.",
                        Modifier.padding(start = 16.dp, end = 16.dp, top = 10.dp), color = Body, fontSize = 14.sp, lineHeight = 19.sp,
                    )
                    PullToRefreshBox(m.busy && drag == null && m.waiting == 0, { m.sync() }, Modifier.weight(1f).fillMaxWidth()) {
                        Box(
                            Modifier.fillMaxSize().pointerInput(Unit) {
                                awaitEachGesture {
                                    val down = awaitFirstDown(requireUnconsumed = false)
                                    val held = awaitLongPressOrCancellation(down.id) ?: return@awaitEachGesture
                                    pickNow(held.position)
                                    if (drag == null) return@awaitEachGesture
                                    try {
                                        // First in line, so the columns under the finger never scroll with it.
                                        while (true) {
                                            val change = awaitPointerEvent(PointerEventPass.Initial).changes.firstOrNull { it.id == down.id } ?: break
                                            change.consume()
                                            if (!change.pressed) break
                                            drag?.finger = change.position
                                        }
                                    } finally {
                                        dropNow()
                                    }
                                }
                            },
                        ) {
                            HorizontalPager(pager, Modifier.fillMaxSize(), userScrollEnabled = drag == null, key = { columns.getOrElse(it) { "" } }) { page ->
                                val lines = rows(page)
                                // At the top, stay at the top when another card becomes first: the list would
                                // follow the old first card down and hide the new one.
                                remember(lines.firstOrNull()?.key) {
                                    Snapshot.withoutReadObservation {
                                        val l = lists[page]
                                        if (l.firstVisibleItemIndex == 0 && l.firstVisibleItemScrollOffset == 0) l.requestScrollToItem(0)
                                    }
                                }
                                LazyColumn(
                                    Modifier.fillMaxSize(), lists[page], userScrollEnabled = drag == null,
                                    contentPadding = PaddingValues(start = 12.dp, end = 12.dp, top = 12.dp, bottom = 96.dp),
                                    verticalArrangement = Arrangement.spacedBy(10.dp),
                                ) {
                                    if (lines.isEmpty()) item {
                                        Text(
                                            if (filtered) "Nothing here matches." else EMPTY[columns[page]] ?: "Nothing here.",
                                            Modifier.fillMaxWidth().padding(32.dp), color = Muted, fontSize = 16.sp, textAlign = TextAlign.Center,
                                        )
                                    }
                                    itemsIndexed(lines, key = { _, r -> r.key }) { _, r ->
                                        when (r) {
                                            is Row.More -> OutlinedButton({ unfolded += r.project }, Modifier.animateItem().fillMaxWidth().heightIn(min = 48.dp), shape = RoundedCornerShape(14.dp)) { Text("Show ${r.n} more for ${r.name}", fontSize = 15.sp) }
                                            is Row.Card -> board.cards[r.id]?.let { c ->
                                                CardFace(
                                                    c, columns[page], showAi, Modifier.animateItem().then(
                                                        if (drag?.id == r.id) Modifier.border(2.dp, Accent, RoundedCornerShape(14.dp)).alpha(0f) else Modifier,
                                                    ),
                                                    columns, onMove = { toTop(c.id, it) },
                                                ) { open = c.id }
                                            }
                                        }
                                    }
                                }
                            }
                            drag?.let { d ->
                                board.cards[d.id]?.let { c ->
                                    CardFace(
                                        c, columns[d.page], showAi,
                                        Modifier.offset { IntOffset((d.finger.x - d.grab.x).roundToInt(), (d.finger.y - d.grab.y).roundToInt()) }
                                            .width(with(density) { d.width.toDp() }).shadow(16.dp, RoundedCornerShape(14.dp)).border(2.dp, Color.White, RoundedCornerShape(14.dp)),
                                        emptyList(), {}, null,
                                    )
                                }
                            }
                        }
                    }
                }
            }
        }
        SnackbarHost(snack, Modifier.align(Alignment.BottomCenter).padding(8.dp)) {
            Snackbar(it, containerColor = Color(0xFF24344A), contentColor = Color.White, actionColor = Accent, shape = RoundedCornerShape(12.dp))
        }
    }

    open?.let { id ->
        val c = board?.cards?.get(id)
        if (c == null) open = null
        else ModalBottomSheet({ open = null }, sheetState = rememberModalBottomSheetState(skipPartiallyExpanded = true), containerColor = Panel) {
            Details(c, board, columns) { col -> open = null; toTop(id, col) }
        }
    }
}

@Composable
private fun Header(
    search: String?, onType: (String) -> Unit, onBack: (() -> Unit)?, onSearch: () -> Unit, showAi: Boolean, onShowAi: () -> Unit, onAi: () -> Unit, onCheck: () -> Unit,
) {
    var menu by remember { mutableStateOf(false) }
    Row(Modifier.fillMaxWidth().padding(horizontal = 4.dp), verticalAlignment = Alignment.CenterVertically) {
        if (onBack != null) IconButton(onBack) { Icon(Icons.AutoMirrored.Filled.ArrowBack, "Back", tint = Color.White) }
        else Spacer(Modifier.width(12.dp))
        if (search == null) Text(
            "Your board", Modifier.weight(1f).semantics { heading() }, fontSize = 24.sp, fontFamily = Display,
            fontWeight = FontWeight.Bold, color = Color.White,
        ) else {
            val focus = remember { FocusRequester() }
            OutlinedTextField(
                search, onType, placeholder = { Text("Search your projects", maxLines = 1) }, singleLine = true,
                modifier = Modifier.weight(1f).padding(vertical = 4.dp).focusRequester(focus), shape = RoundedCornerShape(14.dp),
            )
            LaunchedEffect(Unit) { focus.requestFocus() }
        }
        IconButton(onSearch) { Icon(if (search != null) Icons.Filled.Close else Icons.Filled.Search, if (search != null) "Close search" else "Search", tint = Color.White) }
        Box {
            IconButton({ menu = true }) { Icon(Icons.Filled.MoreVert, "Menu", tint = Color.White) }
            Menu(menu, { menu = false }) {
                DropdownMenuItem({ Text("Use the AI's suggested order") }, { menu = false; onAi() })
                DropdownMenuItem({ Text(if (showAi) "Hide the AI's suggestions" else "Show the AI's suggestions") }, { menu = false; onShowAi() })
                DropdownMenuItem({ Text("Check for changes") }, { menu = false; onCheck() })
            }
        }
    }
}

/** A menu with an edge: the plain one was the cards' own colour and read as loose words on top of them. */
@Composable
private fun Menu(open: Boolean, close: () -> Unit, content: @Composable ColumnScope.() -> Unit) = DropdownMenu(
    open, close, shape = RoundedCornerShape(14.dp), containerColor = Color(0xFF2A3B52), shadowElevation = 16.dp,
    border = androidx.compose.foundation.BorderStroke(1.dp, Color(0xFF5B7290)), content = content,
)

/** A button that narrows the board to one choice; lit while it does. */
@Composable
private fun Filter(
    all: String, now: String?, choices: Map<String, String>, icon: @Composable (String?) -> Unit, modifier: Modifier, pick: (String?) -> Unit,
) {
    var menu by remember { mutableStateOf(false) }
    Box(modifier) {
        Surface(
            onClick = { menu = true }, shape = RoundedCornerShape(12.dp), color = if (now == null) Panel else Color(0xFF1D3A5F),
            border = androidx.compose.foundation.BorderStroke(1.dp, if (now == null) Line else Accent), modifier = Modifier.fillMaxWidth().heightIn(min = 48.dp),
        ) {
            Row(Modifier.padding(start = 14.dp, end = 8.dp), verticalAlignment = Alignment.CenterVertically) {
                Text(now?.let { choices[it] ?: it } ?: all, Modifier.weight(1f), fontSize = 15.sp, color = Color.White, maxLines = 1, overflow = TextOverflow.Ellipsis)
                Icon(Icons.Filled.ArrowDropDown, null, tint = Muted)
            }
        }
        Menu(menu, { menu = false }) {
            DropdownMenuItem({ Text(all) }, { menu = false; pick(null) })
            choices.forEach { (k, label) -> DropdownMenuItem({ Text(label) }, { menu = false; pick(k) }, leadingIcon = if (k in KINDS) ({ icon(k) }) else null) }
        }
    }
}

/** The computer is away: whose copy this is, and what happens to moves made now. */
@Composable
private fun Away(m: BoardModel, openWithFinger: () -> Unit) {
    Row(
        Modifier.fillMaxWidth().background(Color(0xFF2A2410)).padding(start = 16.dp, end = 8.dp, top = 6.dp, bottom = 6.dp),
        verticalAlignment = Alignment.CenterVertically, horizontalArrangement = Arrangement.spacedBy(8.dp),
    ) {
      Column(Modifier.weight(1f)) {
        val at = Date(m.heard)
        val time = if (System.currentTimeMillis() - m.heard < 12 * 3_600_000L) DateFormat.getTimeInstance(DateFormat.SHORT) else DateFormat.getDateTimeInstance(DateFormat.MEDIUM, DateFormat.SHORT)
        val copy = if (m.board != null && m.heard > 0) " Board from ${time.format(at)}." else ""
        Text((if (m.needsFinger) "Your home computer is back." else "Can't reach your home computer.") + copy, color = Color(0xFFFDE68A), fontSize = 14.sp, lineHeight = 19.sp)
        if (m.board != null) Text(
            when (m.waiting) {
                0 -> "Moves you make now are sent when it's back."
                1 -> "1 move is kept here and sent when it's back."
                else -> "${m.waiting} moves are kept here and sent when it's back."
            },
            color = Body, fontSize = 14.sp, lineHeight = 19.sp,
        )
      }
        OutlinedButton({ if (m.needsFinger) openWithFinger() else m.sync() }, enabled = !m.busy, contentPadding = PaddingValues(horizontal = 12.dp)) {
            Text(if (m.needsFinger) "Open" else if (m.busy) "Trying..." else "Try again", fontSize = 15.sp)
        }
    }
}

@Composable
private fun KindIcon(kind: String, size: Int) {
    val path = remember(kind) { PathParser().parsePathString(kindOf(kind).second).toPath() }
    Canvas(Modifier.size(size.dp)) {
        scale(this.size.width / 24f, pivot = Offset.Zero) {
            drawPath(path, Color.White, style = Stroke(2.2f, cap = StrokeCap.Round, join = StrokeJoin.Round))
        }
    }
}

@Composable
private fun KindChip(kind: String) {
    Row(
        Modifier.clip(CircleShape).background(Color(0xFF24344A)).padding(start = 9.dp, end = 12.dp, top = 5.dp, bottom = 5.dp),
        verticalAlignment = Alignment.CenterVertically, horizontalArrangement = Arrangement.spacedBy(6.dp),
    ) {
        KindIcon(kind, 16)
        Text(kindOf(kind).first, fontSize = 14.sp, fontWeight = FontWeight.SemiBold, color = Color.White, maxLines = 1)
    }
}

@Composable
private fun CardFace(
    c: BoardCard, column: String, showAi: Boolean, modifier: Modifier, columns: List<String>, onMove: (String) -> Unit, onOpen: (() -> Unit)?,
) {
    val tint = colour(c)
    var menu by remember { mutableStateOf(false) }
    Surface(color = Panel, shape = RoundedCornerShape(14.dp), border = androidx.compose.foundation.BorderStroke(1.dp, Color(0xFF22303F)), modifier = modifier) {
        Column(
            Modifier.fillMaxWidth().then(if (onOpen != null) Modifier.clickable(onClick = onOpen) else Modifier)
                .drawWithContent { drawContent(); drawRect(tint, size = Size(6.dp.toPx(), size.height)) }
                .padding(start = 18.dp, bottom = 14.dp),
        ) {
            Row(verticalAlignment = Alignment.CenterVertically) {
                Box(Modifier.size(12.dp).clip(CircleShape).background(tint))
                Text(
                    c.name, Modifier.weight(1f).padding(start = 8.dp), fontSize = 18.sp, fontWeight = FontWeight.Bold, color = Color.White,
                    maxLines = 1, overflow = TextOverflow.Ellipsis,
                )
                Box {
                    IconButton({ menu = true }) { Icon(Icons.Filled.MoreVert, "Move ${c.name}", tint = Muted) }
                    Menu(menu, { menu = false }) { MoveChoices(column, columns) { menu = false; onMove(it) } }
                }
            }
            val quiet = listOfNotNull(
                c.pct?.let { "$it% done" },
                // Waiting on you says what is asked; a late date there read as blame (judges, 14 Dec).
                c.due(column).takeIf { it.isNotEmpty() && c.ask.isBlank() },
            )
            Row(Modifier.padding(end = 14.dp), verticalAlignment = Alignment.CenterVertically, horizontalArrangement = Arrangement.spacedBy(10.dp)) {
                KindChip(c.kind)
                if (!c.walled) Text(quiet.joinToString("  ·  "), fontSize = 14.sp, color = Soft, maxLines = 2, overflow = TextOverflow.Ellipsis)
            }
            Text(
                c.says, Modifier.padding(top = 8.dp, end = 14.dp), fontSize = 16.sp, lineHeight = 22.sp, color = Color(0xFFE6EDF5),
                maxLines = 2, overflow = TextOverflow.Ellipsis,
            )
            if (showAi) Text(
                "The AI suggests: number ${c.aiRank}" + (if (c.aiColumn != column) " in ${c.aiColumn}" else ""),
                Modifier.padding(top = 6.dp, end = 14.dp), fontSize = 14.sp, color = Accent,
            )
        }
    }
}

@Composable
private fun MoveChoices(column: String, columns: List<String>, go: (String) -> Unit) {
    Text("Move to", Modifier.padding(horizontal = 12.dp, vertical = 8.dp).semantics { heading() }, fontSize = 14.sp, fontWeight = FontWeight.Bold, color = Body)
    DropdownMenuItem({ Text("Top of $column", fontSize = 16.sp) }, { go(column) })
    columns.filter { it != column }.forEach { col -> DropdownMenuItem({ Text(col, fontSize = 16.sp) }, { go(col) }) }
}

@Composable
private fun Section(title: String) =
    Text(title, Modifier.padding(top = 18.dp, bottom = 4.dp).semantics { heading() }, fontSize = 14.sp, fontWeight = FontWeight.Bold, color = Soft)

@Composable
private fun Details(c: BoardCard, board: Board, columns: List<String>, onMove: (String) -> Unit) {
    val column = board.column(c.id)
    var all by remember { mutableStateOf(false) }
    var moving by remember { mutableStateOf(false) }
    Column(Modifier.fillMaxWidth().verticalScroll(rememberScrollState()).padding(start = 20.dp, end = 20.dp, bottom = 28.dp)) {
        Row(verticalAlignment = Alignment.CenterVertically) {
            Box(Modifier.size(14.dp).clip(CircleShape).background(colour(c)))
            Text(c.name, Modifier.weight(1f).padding(start = 10.dp, end = 10.dp), fontSize = 22.sp, fontWeight = FontWeight.Bold, color = Color.White)
            KindChip(c.kind)
        }
        if (c.walled) {
            Text("Law projects show only their name here. Their client work stays private.", Modifier.padding(top = 14.dp), fontSize = 16.sp, lineHeight = 22.sp, color = Body)
        } else {
            Text(c.says, Modifier.padding(top = 10.dp), fontSize = 18.sp, lineHeight = 25.sp, color = Color.White)
            if (c.ask.isNotBlank()) Text("Part of: ${c.title}", Modifier.padding(top = 4.dp), fontSize = 15.sp, lineHeight = 21.sp, color = Muted)
            val due = c.due(column)
            Text(
                (c.pct?.let { "$it% done, ${c.done} of ${c.total} steps" } ?: "No steps written yet") + if (due.isEmpty()) "" else "  ·  $due",
                Modifier.padding(top = 12.dp, bottom = 8.dp), fontSize = 15.sp, color = Body,
            )
            c.pct?.let { pct ->
                LinearProgressIndicator(
                    { pct / 100f }, Modifier.fillMaxWidth().height(8.dp).clip(CircleShape), color = Accent, trackColor = Line, drawStopIndicator = {},
                )
            }
            if (c.waiting.isNotEmpty()) {
                Section("Waiting on you, in full")
                c.waiting.forEach {
                    Row(Modifier.padding(vertical = 6.dp)) {
                        Box(Modifier.padding(top = 7.dp).size(8.dp).clip(CircleShape).background(Accent))
                        Text(it, Modifier.padding(start = 12.dp), fontSize = 16.sp, lineHeight = 22.sp, color = Body)
                    }
                }
            }
            c.steps.firstOrNull { !it.done }?.takeIf { it.text !in c.waiting }?.let { Section("Next step"); Text(it.text, fontSize = 16.sp, lineHeight = 22.sp, color = Body) }
        }
        Spacer(Modifier.height(16.dp))
        Box {
            OutlinedButton({ moving = true }, Modifier.fillMaxWidth().height(50.dp), shape = RoundedCornerShape(14.dp)) { Text("Move to...", fontSize = 16.sp) }
            Menu(moving, { moving = false }) { MoveChoices(column, columns) { moving = false; onMove(it) } }
        }
        if (!c.walled) {
            if (c.steps.isNotEmpty()) {
                TextButton({ all = !all }, Modifier.padding(top = 8.dp), contentPadding = PaddingValues(0.dp)) {
                    Text(if (all) "Hide the steps" else if (c.steps.size == 1) "See the step" else "See all ${c.steps.size} steps", fontSize = 16.sp)
                }
                if (all) c.steps.forEach { StepLine(it.text, it.done, Muted) }
            }
            Section("The AI suggests")
            val at = board.order[column].orEmpty().indexOf(c.id) + 1
            Text(
                "Number ${c.aiRank} in ${c.aiColumn}, because ${c.why.ifBlank { "it has no signals yet" }.trimEnd('.')}. You have it at number $at in $column.",
                fontSize = 16.sp, lineHeight = 22.sp, color = Body,
            )
            if (c.goal.isNotBlank()) { Section("Project goal"); Text(c.goal, fontSize = 16.sp, lineHeight = 22.sp, color = Body) }
        }
    }
}

@Composable
private fun StepLine(text: String, done: Boolean, ring: Color) {
    Row(Modifier.padding(vertical = 6.dp)) {
        Box(
            Modifier.padding(top = 2.dp).size(18.dp).clip(RoundedCornerShape(5.dp)).background(if (done) Good else ring)
                .padding(1.5.dp).clip(RoundedCornerShape(4.dp)).background(if (done) Good else Panel),
            contentAlignment = Alignment.Center,
        ) { if (done) Icon(Icons.Filled.Check, "Done", Modifier.size(14.dp), tint = Navy) }
        Text(text, Modifier.padding(start = 12.dp), fontSize = 15.sp, lineHeight = 21.sp, color = if (done) Muted else Body)
    }
}
