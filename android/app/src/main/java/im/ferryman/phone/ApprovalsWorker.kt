package im.ferryman.phone

import android.app.NotificationChannel
import android.app.NotificationManager
import android.app.PendingIntent
import android.content.Context
import android.content.Intent
import androidx.core.app.NotificationCompat
import androidx.work.Constraints
import androidx.work.ExistingPeriodicWorkPolicy
import androidx.work.NetworkType
import androidx.work.OneTimeWorkRequestBuilder
import androidx.work.PeriodicWorkRequestBuilder
import androidx.work.WorkManager
import androidx.work.Worker
import androidx.work.WorkerParameters
import java.util.concurrent.TimeUnit

/**
 * Every 15 minutes (Android's shortest period), and whenever the app opens: anything new
 * waiting for Josh becomes a notification; tapping it opens the app, where approving asks
 * for the fingerprint.
 */
class ApprovalsWorker(ctx: Context, params: WorkerParameters) : Worker(ctx, params) {
    override fun doWork(): Result {
        val c = applicationContext
        Vault.tag(c)
        // Never in the middle of using it: installing closes the app.
        if (!MainActivity.showing) try {
            Updater.check(c)
        } catch (e: Exception) { /* next time */ }
        val header = Vault.notifyHeader(c) ?: return Result.success()
        val nm = c.getSystemService(NotificationManager::class.java)
        try {
            Outbox.flush(c)
            conciergeNew(c, nm)
        } catch (e: Exception) { /* next time */ }
        nm.createNotificationChannel(
            NotificationChannel(CHANNEL, "Waiting for your approval", NotificationManager.IMPORTANCE_HIGH)
        )
        val items = try {
            Api.approvalsForNotify(Vault.ensureBase(c), header)
        } catch (e: Exception) {
            // Home is off: the relay still says whether a home machine left new asks. The
            // asks stay sealed until Josh opens the app with his fingerprint.
            if (Signer.ready(c) && relayHasNew(c, nm)) return Result.success()
            quiet(c, nm)
            return Result.retry()
        }
        // Heard from the computer: any "can't reach" warning is stale.
        Vault.setLastHeard(c, System.currentTimeMillis())
        nm.cancel(QUIET_ID)
        val seen = Vault.seen(c)
        val now = mutableSetOf<String>()
        for (i in 0 until items.length()) {
            val item = items.getJSONObject(i)
            val project = item.optString("project")
            val id = item.optString("id")
            val key = "$project/$id"
            now += key
            if (key in seen) continue
            val open = PendingIntent.getActivity(
                c, key.hashCode(), Intent(c, MainActivity::class.java).putExtra("tab", 1),
                PendingIntent.FLAG_IMMUTABLE or PendingIntent.FLAG_UPDATE_CURRENT,
            )
            val who = project.replaceFirstChar { it.uppercase() }
            // Only the kind of risk shows, never the question itself.
            val risk = riskOf("${item.optString("title")} ${item.optString("why")}")?.label
            // No answer buttons: approving needs the fingerprint, so a tap opens the card.
            // On the lock screen only "Ferry needs your answer" shows, never the details.
            val hidden = NotificationCompat.Builder(c, CHANNEL)
                .setSmallIcon(R.drawable.ic_notify)
                .setContentTitle("Ferry needs your answer")
                .setContentText("Unlock to read it")
                .build()
            val n = NotificationCompat.Builder(c, CHANNEL)
                .setSmallIcon(R.drawable.ic_notify)
                .setColor(0xFF3B82F6.toInt())
                // What is asked stays in the app (behind the fingerprint), not on a screen anyone can see.
                // Short enough for a lock screen: who, and what kind of risk, in the title.
                .setContentTitle(if (risk != null) "$who: ${risk.lowercase()}" else "$who needs your answer")
                .setContentText("Tap to read and answer")
                .setVisibility(NotificationCompat.VISIBILITY_PRIVATE)
                .setPublicVersion(hidden)
                .setContentIntent(open)
                .setAutoCancel(true)
            try {
                nm.notify(key.hashCode(), n.build())
            } catch (e: SecurityException) { /* notifications not allowed yet */ }
        }
        // Answered elsewhere: take its notification away.
        for (gone in seen - now) nm.cancel(gone.hashCode())
        Vault.setSeen(c, now)
        return Result.success()
    }

    /**
     * One notification for each new concierge message (and the 07:00 brief), tap opens Chat.
     * The lists are sealed under a key that needs a fingerprint, so this can read them only
     * while the app's process still holds the key it opened (ChatKey, memory only, never
     * on disk); once Android ends the process, the phone cannot read them in the background.
     */
    private fun conciergeNew(c: Context, nm: NotificationManager) {
        val key = ChatKey.key ?: return
        val prefs = c.getSharedPreferences("ferry", Context.MODE_PRIVATE)
        val lines = Relay.fetch(key, emptyMap()).second.filter { !it.mine }
        val since = prefs.getString("chat_notified", null)
        val newest = lines.maxOfOrNull { it.at } ?: return
        prefs.edit().putString("chat_notified", newest).apply()
        // The first look only sets the mark: an old conversation is not news.
        if (since == null) return
        nm.createNotificationChannel(NotificationChannel(CHAT, "Your concierge", NotificationManager.IMPORTANCE_HIGH))
        val open = PendingIntent.getActivity(c, CHAT.hashCode(), Intent(c, MainActivity::class.java).putExtra("tab", 0), PendingIntent.FLAG_IMMUTABLE or PendingIntent.FLAG_UPDATE_CURRENT)
        for (l in Chat.fresh(lines, since)) {
            // The words stay in the app, behind the fingerprint.
            val n = NotificationCompat.Builder(c, CHAT)
                .setSmallIcon(R.drawable.ic_notify)
                .setContentTitle(if (l.kind == "brief") "Your morning brief" else "Your concierge wrote")
                .setContentText("Tap to read it")
                .setVisibility(NotificationCompat.VISIBILITY_PRIVATE)
                .setContentIntent(open)
                .setAutoCancel(true)
            try { nm.notify(l.key.hashCode(), n.build()) } catch (e: SecurityException) { /* not allowed yet */ }
        }
    }

    /**
     * Whether a home machine left a newer ask list on the relay than last time; if so, one
     * notification. Only times are read: the lists stay sealed until the app is opened.
     */
    private fun relayHasNew(c: Context, nm: NotificationManager): Boolean {
        val slots = try { Relay.slots() } catch (e: Exception) { return false }
        val newest = (0 until slots.length()).maxOfOrNull { slots.getJSONObject(it).optLong("at") } ?: 0L
        val prefs = c.getSharedPreferences("ferry", Context.MODE_PRIVATE)
        if (newest > prefs.getLong("relay_at", 0L)) {
            prefs.edit().putLong("relay_at", newest).apply()
            val open = PendingIntent.getActivity(
                c, RELAY_ID, Intent(c, MainActivity::class.java).putExtra("tab", 1), PendingIntent.FLAG_IMMUTABLE or PendingIntent.FLAG_UPDATE_CURRENT,
            )
            val n = NotificationCompat.Builder(c, CHANNEL)
                .setSmallIcon(R.drawable.ic_notify)
                .setContentTitle("Something may be waiting for you")
                .setContentText("Your computers are off; open Ferry to see it through the relay.")
                .setOnlyAlertOnce(true)
                .setContentIntent(open)
            try {
                nm.notify(RELAY_ID, n.build())
            } catch (e: SecurityException) { /* notifications not allowed yet */ }
        }
        return true
    }

    /** The phone has the internet but not the computer: say so once it has lasted, never fail silently. */
    private fun quiet(c: Context, nm: NotificationManager) {
        val heard = Vault.lastHeard(c)
        if (heard == 0L || System.currentTimeMillis() - heard < QUIET_AFTER) return
        val at = java.text.DateFormat.getTimeInstance(java.text.DateFormat.SHORT).format(java.util.Date(heard))
        val open = PendingIntent.getActivity(
            c, QUIET_ID, Intent(c, MainActivity::class.java).putExtra("tab", 1), PendingIntent.FLAG_IMMUTABLE or PendingIntent.FLAG_UPDATE_CURRENT,
        )
        val n = NotificationCompat.Builder(c, CHANNEL)
            .setSmallIcon(R.drawable.ic_notify)
            .setColor(0xFFF87171.toInt())
            .setContentTitle("Ferry can't reach your computer")
            .setContentText("Last heard at $at. Questions may be waiting. Tap to fix it.")
            .setOnlyAlertOnce(true)
            .setContentIntent(open)
        try {
            nm.notify(QUIET_ID, n.build())
        } catch (e: SecurityException) { /* notifications not allowed yet */ }
    }

    companion object {
        const val CHANNEL = "approvals"
        private const val CHAT = "concierge"
        private const val QUIET_ID = 7001
        private const val RELAY_ID = 7002
        private const val QUIET_AFTER = 30 * 60 * 1000L
        private val online = Constraints.Builder().setRequiredNetworkType(NetworkType.CONNECTED).build()

        fun schedule(c: Context) {
            val wm = WorkManager.getInstance(c)
            wm.enqueueUniquePeriodicWork(
                "approvals", ExistingPeriodicWorkPolicy.KEEP,
                PeriodicWorkRequestBuilder<ApprovalsWorker>(15, TimeUnit.MINUTES).setConstraints(online).build(),
            )
            wm.enqueue(OneTimeWorkRequestBuilder<ApprovalsWorker>().setConstraints(online).build())
        }
    }
}
