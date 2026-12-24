package dev.scribe.scribe_mobile

import android.app.PendingIntent
import android.content.BroadcastReceiver
import android.content.Context
import android.content.Intent
import android.content.pm.PackageInfo
import android.content.pm.PackageInstaller
import android.net.ConnectivityManager
import android.net.NetworkCapabilities
import android.net.nsd.NsdManager
import android.net.nsd.NsdServiceInfo
import android.os.Build
import android.os.Handler
import android.os.Looper
import android.provider.Settings
import android.security.keystore.KeyGenParameterSpec
import android.security.keystore.KeyProperties
import android.util.AtomicFile
import android.view.WindowManager
import io.flutter.embedding.android.FlutterActivity
import io.flutter.embedding.engine.FlutterEngine
import java.io.File
import java.io.IOException
import java.net.Inet4Address
import java.security.GeneralSecurityException
import java.security.KeyStore
import java.util.concurrent.Executors
import javax.crypto.Cipher
import javax.crypto.KeyGenerator
import javax.crypto.SecretKey
import javax.crypto.spec.GCMParameterSpec

/**
 * Where Android reports how installing an update went. A receiver rather than
 * the activity: Android may not start an activity for an app that is in the
 * background, or gone, and the answer must not depend on that.
 */
class UpdateReceiver : BroadcastReceiver() {
    override fun onReceive(context: Context, intent: Intent) {
        listener?.invoke(intent)
    }

    companion object {
        /** The running activity, while there is one to tell. */
        var listener: ((Intent) -> Unit)? = null
    }
}

/**
 * Android's answers to what the app asks of a phone. The questions, their
 * limits and the error codes are written once in pigeons/device.dart, which
 * generates the interfaces implemented here; what a failure says to the user
 * is decided in Dart.
 */
class MainActivity : FlutterActivity(), DeviceApi, UpdateApi {
    private val storageExecutor = Executors.newSingleThreadExecutor()
    private val alias = "scribe-mobile-state-v1"
    // The Dart call waiting to hear how installing an update went.
    private var installing: ((Result<Unit>) -> Unit)? = null

    override fun configureFlutterEngine(flutterEngine: FlutterEngine) {
        super.configureFlutterEngine(flutterEngine)
        // Terminal content and device credentials must not enter screenshots or recents.
        window.addFlags(WindowManager.LayoutParams.FLAG_SECURE)
        UpdateReceiver.listener = { intent -> runOnUiThread { updateStatus(intent) } }
        val messenger = flutterEngine.dartExecutor.binaryMessenger
        DeviceApi.setUp(messenger, this)
        UpdateApi.setUp(messenger, this)
    }

    override fun vpnActive(): Boolean {
        val manager = getSystemService(ConnectivityManager::class.java)
        val capabilities = manager.getNetworkCapabilities(manager.activeNetwork)
        return capabilities?.hasTransport(NetworkCapabilities.TRANSPORT_VPN) == true
    }

    override fun appVersion(): AppVersion {
        val info = packageManager.getPackageInfo(packageName, 0)
        return AppVersion(info.versionName ?: "", versionCode(info))
    }

    // The name its owner gave the phone, or its model where Android keeps none.
    override fun deviceName(): String =
        Settings.Global.getString(contentResolver, Settings.Global.DEVICE_NAME) ?: Build.MODEL

    override fun loadState(callback: (Result<ByteArray?>) -> Unit) = stored(callback) { readState() }

    override fun saveState(state: ByteArray, callback: (Result<Unit>) -> Unit) = stored(callback) {
        require(state.size <= maxStateBytes)
        writeState(state)
    }

    /** Run one storage request off the main thread and answer it on it. */
    private fun <T> stored(callback: (Result<T>) -> Unit, work: () -> T) {
        storageExecutor.execute {
            val answer = try {
                Result.success(work())
            } catch (error: GeneralSecurityException) {
                Result.failure(FlutterError(errorLocked))
            } catch (error: IOException) {
                Result.failure(FlutterError(errorStorage))
            } catch (error: IllegalArgumentException) {
                Result.failure(FlutterError(errorInvalidState))
            }
            runOnUiThread { callback(answer) }
        }
    }

    override fun discoverHosts(
        serviceType: String,
        windowMs: Long,
        limit: Long,
        callback: (Result<List<HostAdvert>>) -> Unit,
    ) {
        val manager = getSystemService(NsdManager::class.java)
        val main = Handler(Looper.getMainLooper())
        val found = mutableListOf<HostAdvert>()
        val waiting = ArrayDeque<NsdServiceInfo>()
        var resolving = false
        var finished = false
        // Android before 14 resolves one service at a time, so queue them.
        fun resolveNext() {
            if (resolving || finished) return
            val next = waiting.removeFirstOrNull() ?: return
            resolving = true
            manager.resolveService(next, object : NsdManager.ResolveListener {
                override fun onResolveFailed(info: NsdServiceInfo, code: Int) {
                    main.post { resolving = false; resolveNext() }
                }

                override fun onServiceResolved(info: NsdServiceInfo) {
                    main.post {
                        // Prefer IPv4: a link-local IPv6 address needs a scope to dial.
                        val modern = if (Build.VERSION.SDK_INT >= 34) info.hostAddresses else emptyList()
                        val address = (modern.firstOrNull { it is Inet4Address } ?: info.host)?.hostAddress
                        if (address != null && found.size < limit) {
                            found.add(HostAdvert(info.serviceName, address, info.port.toLong()))
                        }
                        resolving = false
                        resolveNext()
                    }
                }
            })
        }
        val listener = object : NsdManager.DiscoveryListener {
            override fun onServiceFound(info: NsdServiceInfo) {
                main.post { waiting.add(info); resolveNext() }
            }

            override fun onStartDiscoveryFailed(type: String, code: Int) {
                main.post {
                    if (!finished) {
                        finished = true
                        callback(Result.failure(FlutterError(errorDiscovery)))
                    }
                }
            }

            override fun onDiscoveryStarted(type: String) {}
            override fun onDiscoveryStopped(type: String) {}
            override fun onServiceLost(info: NsdServiceInfo) {}
            override fun onStopDiscoveryFailed(type: String, code: Int) {}
        }
        manager.discoverServices(serviceType, NsdManager.PROTOCOL_DNS_SD, listener)
        main.postDelayed({
            if (!finished) {
                finished = true
                manager.stopServiceDiscovery(listener)
                callback(Result.success(found))
            }
        }, windowMs)
    }

    /**
     * Hand a downloaded APK to Android as an update to this app. Android
     * installs it only if the key that signed this app signed it too, so the
     * file needs no checking here. The answer comes back to [updateStatus];
     * a success never does, because replacing the app ends this process.
     */
    override fun installUpdate(path: String, callback: (Result<Unit>) -> Unit) {
        if (installing != null) {
            callback(Result.failure(FlutterError(errorBusy, "An update is already installing.")))
            return
        }
        installing = callback
        storageExecutor.execute {
            try {
                // Android would reinstall the version already here, and a
                // file for some other app has no business in this session.
                val archive = packageManager.getPackageArchiveInfo(path, 0)
                val own = packageManager.getPackageInfo(packageName, 0)
                if (archive == null || archive.packageName != packageName || versionCode(archive) <= versionCode(own)) {
                    runOnUiThread { installed(errorInstallFailed, "The download is not a newer Scribe. Try again later.") }
                    return@execute
                }
                val installer = packageManager.packageInstaller
                val parameters = PackageInstaller.SessionParams(PackageInstaller.SessionParams.MODE_FULL_INSTALL)
                // Nothing but this app may come out of the session.
                parameters.setAppPackageName(packageName)
                // An app may update itself without a prompt from Android 12;
                // where Android wants one anyway it says so in its answer.
                if (Build.VERSION.SDK_INT >= 31) {
                    parameters.setRequireUserAction(PackageInstaller.SessionParams.USER_ACTION_NOT_REQUIRED)
                }
                val id = installer.createSession(parameters)
                installer.openSession(id).use { session ->
                    val file = File(path)
                    session.openWrite("scribe.apk", 0, file.length()).use { output ->
                        file.inputStream().use { it.copyTo(output) }
                        session.fsync(output)
                    }
                    // Android fills the outcome in, so the intent must be mutable,
                    // and a mutable one must name its receiver outright.
                    val flags = PendingIntent.FLAG_UPDATE_CURRENT or
                        (if (Build.VERSION.SDK_INT >= 31) PendingIntent.FLAG_MUTABLE else 0)
                    val answer = Intent(this, UpdateReceiver::class.java)
                    session.commit(PendingIntent.getBroadcast(this, id, answer, flags).intentSender)
                }
            } catch (error: IOException) {
                runOnUiThread { installed(errorInstallFailed, "The update could not be read.") }
            } catch (error: SecurityException) {
                runOnUiThread { installed(errorInstallFailed, "Android did not allow the update.") }
            }
        }
    }

    private fun versionCode(info: PackageInfo) =
        if (Build.VERSION.SDK_INT >= 28) info.longVersionCode else info.versionCode.toLong()

    /** Answer the Dart call that started an install, once. */
    private fun installed(code: String, message: String) {
        installing?.invoke(Result.failure(FlutterError(code, message)))
        installing = null
    }

    private fun updateStatus(intent: Intent) {
        when (intent.getIntExtra(PackageInstaller.EXTRA_STATUS, PackageInstaller.STATUS_FAILURE)) {
            PackageInstaller.STATUS_PENDING_USER_ACTION -> {
                // Android wants the user to confirm, or to allow this app to
                // install at all; the screen for that is in the intent.
                val confirm = if (Build.VERSION.SDK_INT >= 33) {
                    intent.getParcelableExtra(Intent.EXTRA_INTENT, Intent::class.java)
                } else {
                    intent.getParcelableExtra(Intent.EXTRA_INTENT)
                }
                if (confirm == null) installed(errorInstallFailed, "Android could not ask to install the update.")
                else startActivity(confirm)
            }
            PackageInstaller.STATUS_SUCCESS -> {
                installing?.invoke(Result.success(Unit))
                installing = null
            }
            PackageInstaller.STATUS_FAILURE_ABORTED -> installed(errorCancelled, "The update was cancelled.")
            PackageInstaller.STATUS_FAILURE_STORAGE ->
                installed(errorInstallFailed, "There is not enough space to install the update.")
            PackageInstaller.STATUS_FAILURE_INVALID ->
                installed(errorInstallFailed, "The update file was damaged. Try again.")
            PackageInstaller.STATUS_FAILURE_CONFLICT, PackageInstaller.STATUS_FAILURE_INCOMPATIBLE ->
                installed(errorInstallFailed, "This update cannot replace the Scribe on this phone.")
            else -> installed(errorInstallFailed, "Android could not install the update.")
        }
    }

    private fun key(create: Boolean): SecretKey {
        val store = KeyStore.getInstance("AndroidKeyStore").apply { load(null) }
        val existing = store.getKey(alias, null)
        if (existing is SecretKey) return existing
        if (!create) throw GeneralSecurityException("Credential wrapping key is absent")
        val parameters = KeyGenParameterSpec.Builder(alias, KeyProperties.PURPOSE_ENCRYPT or KeyProperties.PURPOSE_DECRYPT)
            .setKeySize(256)
            .setBlockModes(KeyProperties.BLOCK_MODE_GCM)
            .setEncryptionPaddings(KeyProperties.ENCRYPTION_PADDING_NONE)
        if (Build.VERSION.SDK_INT >= 28) parameters.setUnlockedDeviceRequired(true)
        return KeyGenerator.getInstance(KeyProperties.KEY_ALGORITHM_AES, "AndroidKeyStore").apply {
            init(parameters.build())
        }.generateKey()
    }

    private fun storage() = AtomicFile(File(noBackupFilesDir, "scribe-state-v1.enc"))

    private fun readState(): ByteArray? {
        val file = storage()
        if (!file.baseFile.exists()) return null
        require(file.baseFile.length() in 29..maxStateBytes + 29)
        val bytes = file.readFully()
        require(bytes[0] == 1.toByte())
        val cipher = Cipher.getInstance("AES/GCM/NoPadding")
        cipher.init(Cipher.DECRYPT_MODE, key(false), GCMParameterSpec(128, bytes.copyOfRange(1, 13)))
        cipher.updateAAD(alias.toByteArray(Charsets.UTF_8))
        return cipher.doFinal(bytes, 13, bytes.size - 13)
    }

    private fun writeState(bytes: ByteArray) {
        val cipher = Cipher.getInstance("AES/GCM/NoPadding")
        cipher.init(Cipher.ENCRYPT_MODE, key(true))
        cipher.updateAAD(alias.toByteArray(Charsets.UTF_8))
        val encrypted = byteArrayOf(1) + cipher.iv + cipher.doFinal(bytes)
        val file = storage()
        val output = file.startWrite()
        try {
            output.write(encrypted)
            file.finishWrite(output)
        } catch (error: IOException) {
            file.failWrite(output)
            throw error
        }
    }

    override fun onDestroy() {
        UpdateReceiver.listener = null
        storageExecutor.shutdown()
        super.onDestroy()
    }
}
