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
 * waiting for Josh becomes a notification with its answers as buttons. A button opens the
 * app, which asks for the fingerprint before it answers.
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
            val n = NotificationCompat.Builder(c, CHANNEL)
                .setSmallIcon(R.drawable.ic_notify)
                .setContentTitle("$project: ${item.optString("title")}")
                .setStyle(NotificationCompat.BigTextStyle().bigText(item.optString("why")))
                .setContentIntent(open)
                .setAutoCancel(true)
            val options = item.optJSONArray("options")
            for (o in 0 until minOf(3, options?.length() ?: 0)) {
                val answer = options!!.getString(o)
                val intent = Intent(c, MainActivity::class.java)
                    .putExtra("project", project).putExtra("id", id).putExtra("answer", answer)
                val pi = PendingIntent.getActivity(
                    c, (key + answer).hashCode(), intent,
                    PendingIntent.FLAG_IMMUTABLE or PendingIntent.FLAG_UPDATE_CURRENT,
                )
                n.addAction(0, answer, pi)
            }
            try {
                nm.notify(key.hashCode(), n.build())
            } catch (e: SecurityException) { /* notifications not allowed yet */ }
        }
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
