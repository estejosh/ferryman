package im.ferryman.phone

import android.content.Context
import android.media.MediaPlayer
import android.media.MediaRecorder
import android.os.Build
import android.os.SystemClock
import java.io.File

/** Hold-to-talk recording: OGG/Opus, mono, 8 kbps (5 minutes is about 300 KB, under home's 360 KB limit). */
class Recorder(private val c: Context) {
    private var rec: MediaRecorder? = null
    private var file: File? = null
    private var started = 0L

    fun start(): Boolean {
        val f = File(c.cacheDir, "voice-out.ogg").also { it.delete() }
        @Suppress("DEPRECATION")
        val r = if (Build.VERSION.SDK_INT >= 31) MediaRecorder(c) else MediaRecorder()
        return try {
            r.setAudioSource(MediaRecorder.AudioSource.MIC)
            r.setOutputFormat(MediaRecorder.OutputFormat.OGG) // API 29; minSdk is 30
            r.setAudioEncoder(MediaRecorder.AudioEncoder.OPUS)
            r.setAudioChannels(1)
            r.setAudioSamplingRate(16000)
            r.setAudioEncodingBitRate(8000)
            r.setMaxDuration(6 * 60 * 1000) // longer than allowed, so a too-long note is refused, not cut
            r.setOutputFile(f.absolutePath)
            r.prepare(); r.start()
            rec = r; file = f; started = SystemClock.elapsedRealtime(); true
        } catch (e: Exception) {
            r.release(); false
        }
    }

    /** Stop; the sound and its length in whole seconds, or null if it was too short to be a note. */
    fun stop(): Pair<ByteArray, Int>? {
        val r = rec ?: return null
        rec = null
        val secs = ((SystemClock.elapsedRealtime() - started) / 1000).toInt()
        val ok = try { r.stop(); true } catch (e: RuntimeException) { false }
        r.release()
        return if (ok && secs >= 1) file!!.readBytes() to secs else null
    }
}

/** One voice line plays at a time; [playing] is its key. */
class Player(private val c: Context, private val changed: (String?) -> Unit) {
    private var mp: MediaPlayer? = null
    var playing: String? = null; private set

    fun toggle(key: String, base64: String) {
        val was = playing
        stop()
        if (was == key) return
        val f = File(c.cacheDir, "voice-in.ogg")
        f.writeBytes(java.util.Base64.getMimeDecoder().decode(base64))
        mp = MediaPlayer().apply {
            setDataSource(f.absolutePath)
            setOnCompletionListener { stop() }
            prepare(); start()
        }
        playing = key; changed(key)
    }

    fun stop() {
        mp?.release(); mp = null
        if (playing != null) { playing = null; changed(null) }
    }
}
