package im.ferryman.phone

import android.app.NotificationChannel
import android.app.NotificationManager
import android.app.PendingIntent
import android.content.BroadcastReceiver
import android.content.Context
import android.content.Intent
import android.content.pm.PackageInstaller
import androidx.core.app.NotificationCompat
import java.io.File

/**
 * Josh's rule: the app updates itself. beastly serves the newest build; when it is newer than
 * this one, the app downloads it and hands it to Android's installer. The first update after a
 * manual install asks once (Android requires it, and "allow from this source" once); from then
 * on Ferry is its own installer and updates go through without a tap.
 */
object Updater {
    /** Ferry is on screen: an update waits rather than closing it under his thumb. */
    @Volatile var showing = false

    fun check(c: Context) {
        val base = Vault.ensureBase(c)
        // beastly first; the relay keeps a copy for when the home machines are off (ADR 0039).
        val fromHome = Api.latestVersion(base)
        val fromRelay = if (fromHome > BuildConfig.VERSION_CODE) 0 else Relay.latestVersion()
        val latest = maxOf(fromHome, fromRelay)
        if (latest <= BuildConfig.VERSION_CODE) return
        if (!c.packageManager.canRequestPackageInstalls()) {
            notify(c, "Ferry update ready", "Allow Ferry to install updates: open Ferry and tap Update.", null)
            return
        }
        val apk = File(c.cacheDir, "ferry-$latest.apk")
        if (fromHome >= fromRelay) Api.download(base, apk) else Relay.download(apk)
        val installer = c.packageManager.packageInstaller
        val params = PackageInstaller.SessionParams(PackageInstaller.SessionParams.MODE_FULL_INSTALL).apply {
            setAppPackageName(c.packageName)
            setRequireUserAction(PackageInstaller.SessionParams.USER_ACTION_NOT_REQUIRED)
        }
        val id = installer.createSession(params)
        installer.openSession(id).use { session ->
            apk.inputStream().use { input ->
                session.openWrite("ferry.apk", 0, apk.length()).use { out ->
                    input.copyTo(out)
                    session.fsync(out)
                }
            }
            val done = PendingIntent.getBroadcast(
                c, id, Intent(c, InstallResult::class.java),
                PendingIntent.FLAG_MUTABLE or PendingIntent.FLAG_UPDATE_CURRENT,
            )
            session.commit(done.intentSender)
        }
        apk.delete()
    }

    internal fun notify(c: Context, title: String, text: String, tap: Intent?) {
        val nm = c.getSystemService(NotificationManager::class.java)
        nm.createNotificationChannel(NotificationChannel("updates", "App updates", NotificationManager.IMPORTANCE_DEFAULT))
        val intent = tap ?: Intent(c, MainActivity::class.java).putExtra("update", true)
        val pi = PendingIntent.getActivity(
            c, 7, intent.addFlags(Intent.FLAG_ACTIVITY_NEW_TASK),
            PendingIntent.FLAG_IMMUTABLE or PendingIntent.FLAG_UPDATE_CURRENT,
        )
        val n = NotificationCompat.Builder(c, "updates")
            .setSmallIcon(R.drawable.ic_notify).setContentTitle(title).setContentText(text)
            .setContentIntent(pi).setAutoCancel(true).build()
        try {
            nm.notify(7, n)
        } catch (e: SecurityException) { /* notifications off */ }
    }
}

/** Android's answer to an install: if it needs Josh's tap, show it (or notify when in the background). */
class InstallResult : BroadcastReceiver() {
    override fun onReceive(c: Context, intent: Intent) {
        if (intent.getIntExtra(PackageInstaller.EXTRA_STATUS, -1) != PackageInstaller.STATUS_PENDING_USER_ACTION) return
        @Suppress("DEPRECATION")
        val confirm = intent.getParcelableExtra<Intent>(Intent.EXTRA_INTENT) ?: return
        // Open in front of him: Android's one question, straight away (15 Dec: a notification was missed).
        if (Updater.showing) runCatching { c.startActivity(confirm.addFlags(Intent.FLAG_ACTIVITY_NEW_TASK)); return }
        Updater.notify(c, "Ferry update ready", "Tap to install the new version.", confirm)
    }
}
