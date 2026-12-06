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
        try {
            Updater.check(c)
        } catch (e: Exception) { /* next time */ }
        val header = Vault.notifyHeader(c) ?: return Result.success()
        val items = try {
            Api.approvalsForNotify(Vault.base(c), header)
        } catch (e: Exception) {
            return Result.retry()
        }
        val seen = Vault.seen(c)
        val now = mutableSetOf<String>()
        val nm = c.getSystemService(NotificationManager::class.java)
        nm.createNotificationChannel(
            NotificationChannel(CHANNEL, "Waiting for your approval", NotificationManager.IMPORTANCE_HIGH)
        )
        for (i in 0 until items.length()) {
            val item = items.getJSONObject(i)
            val project = item.optString("project")
            val id = item.optString("id")
            val key = "$project/$id"
            now += key
            if (key in seen) continue
            val open = PendingIntent.getActivity(
                c, key.hashCode(), Intent(c, MainActivity::class.java),
                PendingIntent.FLAG_IMMUTABLE or PendingIntent.FLAG_UPDATE_CURRENT,
            )
            val who = project.replaceFirstChar { it.uppercase() }
            val title = item.optString("title")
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
                .setContentTitle("$who needs your answer")
                .setContentText(title)
                .setStyle(NotificationCompat.BigTextStyle().bigText(title + "\n\n" + item.optString("why")))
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

    companion object {
        const val CHANNEL = "approvals"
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
