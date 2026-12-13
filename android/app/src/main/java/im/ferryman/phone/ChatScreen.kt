package im.ferryman.phone

import androidx.compose.foundation.background
import androidx.compose.foundation.gestures.detectTapGestures
import androidx.compose.foundation.layout.*
import androidx.compose.foundation.lazy.LazyColumn
import androidx.compose.foundation.lazy.itemsIndexed
import androidx.compose.foundation.lazy.rememberLazyListState
import androidx.compose.foundation.shape.RoundedCornerShape
import androidx.compose.material.icons.Icons
import androidx.compose.material.icons.filled.PlayArrow
import androidx.compose.material.icons.filled.Send
import androidx.compose.material3.*
import androidx.compose.runtime.*
import androidx.compose.ui.Alignment
import androidx.compose.ui.Modifier
import androidx.compose.ui.draw.clip
import androidx.compose.ui.graphics.Color
import androidx.compose.ui.input.pointer.pointerInput
import androidx.compose.ui.text.font.FontWeight
import androidx.compose.ui.unit.dp
import androidx.compose.ui.unit.sp
import kotlinx.coroutines.delay

private val Navy = Color(0xFF0B1320)
private val Mine = Color(0xFF1D4ED8)
private val Theirs = Color(0xFF1E2A3A)
private val Muted = Color(0xFF94A3B8)
private val Body = Color(0xFFD5DEEA)
private val Accent = Color(0xFF60A5FA)

/** What the Chat tab needs from the activity. Stateless, so it is only layout. */
class ChatActions(
    val unlock: () -> Unit, val poll: () -> Unit, val send: (String) -> Unit,
    val record: (Boolean) -> Unit, val play: (ChatLine) -> Unit, val press: (ChatButton) -> Unit,
    val buttonOpen: (ChatButton) -> Boolean, val unlocked: () -> Boolean,
)

@Composable
fun ChatScreen(
    lines: List<ChatLine>, canChat: Boolean, note: String?, playing: String?, recording: Boolean,
    a: ChatActions, undo: @Composable () -> Unit,
) {
    // Re-read the clock and the relay every 3 s while this screen is up (the activity stops polling when it is paused).
    var open by remember { mutableStateOf(a.unlocked()) }
    LaunchedEffect(Unit) { while (true) { open = a.unlocked(); if (open) a.poll(); delay(3_000) } }
    Column(Modifier.fillMaxSize().statusBarsPadding().imePadding()) {
        Text("Your concierge", fontSize = 22.sp, fontWeight = FontWeight.Bold, color = Color.White, modifier = Modifier.padding(start = 20.dp, top = 16.dp, bottom = 8.dp))
        when {
            !canChat -> Info("Chat needs this phone to be a signer. On the Approvals tab, open the menu and choose \"Make this phone a signer\".")
            !open -> Column(Modifier.fillMaxWidth().padding(24.dp), horizontalAlignment = Alignment.CenterHorizontally) {
                Text("Chat is locked. Unlock it with your fingerprint; it stays open for 30 minutes.", color = Body, fontSize = 16.sp)
                Spacer(Modifier.height(16.dp))
                Button(onClick = a.unlock, modifier = Modifier.height(52.dp)) { Text("Unlock chat", fontSize = 17.sp) }
            }
            else -> Conversation(lines, note, playing, recording, a, undo)
        }
    }
}

@Composable
private fun Info(text: String) = Text(text, color = Body, fontSize = 16.sp, lineHeight = 22.sp, modifier = Modifier.padding(24.dp))

@Composable
private fun ColumnScope.Conversation(lines: List<ChatLine>, note: String?, playing: String?, recording: Boolean, a: ChatActions, undo: @Composable () -> Unit) {
    val list = rememberLazyListState()
    // Newest at the bottom: follow it when a line arrives.
    LaunchedEffect(lines.size) { if (lines.isNotEmpty()) list.animateScrollToItem(lines.lastIndex) }
    LazyColumn(Modifier.weight(1f).fillMaxWidth(), state = list, contentPadding = PaddingValues(horizontal = 12.dp, vertical = 8.dp), verticalArrangement = Arrangement.spacedBy(8.dp)) {
        if (lines.isEmpty()) item { Text("Say hello. Your concierge answers here.", color = Muted, fontSize = 15.sp, modifier = Modifier.padding(8.dp)) }
        itemsIndexed(lines, key = { n, l -> "${l.key}#$n" }) { _, l -> Bubble(l, playing, a) }
    }
    note?.let { Text(it, color = Muted, fontSize = 14.sp, modifier = Modifier.padding(horizontal = 20.dp, vertical = 4.dp)) }
    undo()
    var text by remember { mutableStateOf("") }
    Row(Modifier.fillMaxWidth().padding(8.dp), verticalAlignment = Alignment.CenterVertically) {
        OutlinedTextField(
            value = text, onValueChange = { text = it }, modifier = Modifier.weight(1f), maxLines = 4,
            placeholder = { Text(if (recording) "Recording... let go to send" else "Message your concierge") }, enabled = !recording,
        )
        Spacer(Modifier.width(6.dp))
        if (text.isNotBlank()) {
            IconButton(onClick = { a.send(text.trim()); text = "" }, modifier = Modifier.size(52.dp)) { Icon(Icons.Filled.Send, "Send", tint = Accent) }
        } else {
            // Hold to record, let go to send.
            Box(
                Modifier.height(52.dp).clip(RoundedCornerShape(26.dp)).background(if (recording) Color(0xFFDC2626) else Theirs)
                    .padding(horizontal = 14.dp)
                    .pointerInput(Unit) { detectTapGestures(onPress = { a.record(true); tryAwaitRelease(); a.record(false) }) },
                contentAlignment = Alignment.Center,
            ) { Text(if (recording) "Recording" else "Hold to talk", color = Color.White, fontSize = 14.sp) }
        }
    }
}

@Composable
private fun Bubble(l: ChatLine, playing: String?, a: ChatActions) {
    Column(Modifier.fillMaxWidth(), horizontalAlignment = if (l.mine) Alignment.End else Alignment.Start) {
        Column(Modifier.widthIn(max = 300.dp).clip(RoundedCornerShape(16.dp)).background(if (l.mine) Mine else Theirs).padding(12.dp)) {
            if (l.audio != null) {
                Row(Modifier.clickableNoRipple { a.play(l) }, verticalAlignment = Alignment.CenterVertically) {
                    Icon(Icons.Filled.PlayArrow, if (playing == l.key) "Stop" else "Play", tint = Color.White)
                    Text(if (playing == l.key) "Playing... tap to stop" else "Voice note, ${l.durationS} s", color = Color.White, fontSize = 15.sp)
                }
            } else if (l.mine && l.text.isEmpty()) {
                Text("Voice note, ${l.durationS} s", color = Color.White, fontSize = 15.sp)
            }
            val words = if (l.text.isNotEmpty()) l.text else l.transcript
            if (words.isNotEmpty()) Text(words, color = Color.White, fontSize = 16.sp, lineHeight = 22.sp)
            else if (l.mine && l.audio != null) Text("Writing it down...", color = Muted, fontSize = 13.sp)
            if (l.mine && l.text.isNotEmpty() && l.transcript.isNotEmpty() && l.transcript != l.text) Text(l.transcript, color = Muted, fontSize = 13.sp)
            if (l.buttons.isNotEmpty()) Row(Modifier.padding(top = 8.dp), horizontalArrangement = Arrangement.spacedBy(8.dp)) {
                l.buttons.forEach { b ->
                    Button(onClick = { a.press(b) }, enabled = a.buttonOpen(b), colors = ButtonDefaults.buttonColors(containerColor = Color.White, contentColor = Navy)) { Text(b.label) }
                }
            }
        }
        val s = Chat.stateWords(l)
        if (l.mine && s.isNotEmpty()) Text(s, color = Muted, fontSize = 12.sp, modifier = Modifier.padding(top = 2.dp, end = 4.dp))
    }
}

private fun Modifier.clickableNoRipple(onClick: () -> Unit) = this.then(Modifier.pointerInput(Unit) { detectTapGestures { onClick() } })
