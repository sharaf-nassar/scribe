package dev.scribe.scribe_mobile

import android.net.ConnectivityManager
import android.net.NetworkCapabilities
import android.net.nsd.NsdManager
import android.net.nsd.NsdServiceInfo
import android.os.Build
import android.os.Handler
import android.os.Looper
import android.security.keystore.KeyGenParameterSpec
import android.security.keystore.KeyProperties
import android.util.AtomicFile
import android.view.WindowManager
import io.flutter.embedding.android.FlutterActivity
import io.flutter.embedding.engine.FlutterEngine
import io.flutter.plugin.common.MethodChannel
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

class MainActivity : FlutterActivity() {
    private val storageExecutor = Executors.newSingleThreadExecutor()
    private val alias = "scribe-mobile-state-v1"
    private val maxBytes = 65536

    override fun configureFlutterEngine(flutterEngine: FlutterEngine) {
        super.configureFlutterEngine(flutterEngine)
        // Terminal content and device credentials must not enter screenshots or recents.
        window.addFlags(WindowManager.LayoutParams.FLAG_SECURE)
        MethodChannel(flutterEngine.dartExecutor.binaryMessenger, "scribe/platform")
            .setMethodCallHandler { call, result ->
                if (call.method == "vpnActive") {
                    val manager = getSystemService(ConnectivityManager::class.java)
                    val capabilities = manager.getNetworkCapabilities(manager.activeNetwork)
                    result.success(capabilities?.hasTransport(NetworkCapabilities.TRANSPORT_VPN) == true)
                } else if (call.method == "discoverHosts") {
                    discoverHosts(result)
                } else if (call.method == "loadState" || call.method == "saveState") {
                    val bytes = call.arguments as? ByteArray
                    storageExecutor.execute {
                        try {
                            val value = if (call.method == "loadState") loadState() else {
                                require(bytes != null && bytes.size <= maxBytes)
                                saveState(bytes)
                                null
                            }
                            runOnUiThread { result.success(value) }
                        } catch (error: GeneralSecurityException) {
                            runOnUiThread { result.error("credential_unavailable", "Unlock this device or reset its Scribe pairing.", null) }
                        } catch (error: IOException) {
                            runOnUiThread { result.error("storage_unavailable", "Device credential storage is unavailable.", null) }
                        } catch (error: IllegalArgumentException) {
                            runOnUiThread { result.error("invalid_state", "Saved device state is invalid or too large.", null) }
                        }
                    }
                } else {
                    result.notImplemented()
                }
            }
    }

    /**
     * Browse the local network for Scribe hosts for three seconds and return
     * what resolved. The advert is only a hint: the app still verifies the
     * host's real fingerprint when connecting.
     */
    private fun discoverHosts(result: MethodChannel.Result) {
        val manager = getSystemService(NsdManager::class.java)
        val main = Handler(Looper.getMainLooper())
        val found = mutableListOf<Map<String, Any>>()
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
                        if (address != null && found.size < 32) {
                            found.add(mapOf("name" to info.serviceName, "address" to address, "port" to info.port))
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
                        result.error("discovery_unavailable", "Local network discovery is unavailable.", null)
                    }
                }
            }

            override fun onDiscoveryStarted(type: String) {}
            override fun onDiscoveryStopped(type: String) {}
            override fun onServiceLost(info: NsdServiceInfo) {}
            override fun onStopDiscoveryFailed(type: String, code: Int) {}
        }
        manager.discoverServices("_scribe._tcp", NsdManager.PROTOCOL_DNS_SD, listener)
        main.postDelayed({
            if (!finished) {
                finished = true
                manager.stopServiceDiscovery(listener)
                result.success(found)
            }
        }, 3000)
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

    private fun loadState(): ByteArray? {
        val file = storage()
        if (!file.baseFile.exists()) return null
        require(file.baseFile.length() in 29..(maxBytes + 29).toLong())
        val bytes = file.readFully()
        require(bytes[0] == 1.toByte())
        val cipher = Cipher.getInstance("AES/GCM/NoPadding")
        cipher.init(Cipher.DECRYPT_MODE, key(false), GCMParameterSpec(128, bytes.copyOfRange(1, 13)))
        cipher.updateAAD(alias.toByteArray(Charsets.UTF_8))
        return cipher.doFinal(bytes, 13, bytes.size - 13)
    }

    private fun saveState(bytes: ByteArray) {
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
        storageExecutor.shutdown()
        super.onDestroy()
    }
}
