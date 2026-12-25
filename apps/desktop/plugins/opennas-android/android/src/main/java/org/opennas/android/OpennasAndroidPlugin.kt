package org.opennas.android

import android.app.Activity
import android.content.ClipboardManager
import app.tauri.annotation.Command
import app.tauri.annotation.TauriPlugin
import app.tauri.plugin.Invoke
import app.tauri.plugin.JSObject
import app.tauri.plugin.Plugin
import org.json.JSONObject
import java.util.concurrent.Executors

@TauriPlugin
class OpennasAndroidPlugin(private val activity: Activity) : Plugin(activity) {
    private val store = SecretStore(activity.applicationContext)
    private val documents = DocumentFiles(activity.applicationContext)

    // Rust-only bridge. No Tauri IPC permissions are defined or granted.
    @Command
    fun secretGet(invoke: Invoke) = runStoreCommand(invoke) {
        val key = invoke.getArgs().get("key") as String
        resolveValue(invoke, store.get(key))
    }

    @Command
    fun secretSet(invoke: Invoke) = runStoreCommand(invoke) {
        val args = invoke.getArgs()
        store.set(args.get("key") as String, args.get("value") as String)
        invoke.resolve()
    }

    @Command
    fun secretDelete(invoke: Invoke) = runStoreCommand(invoke) {
        val key = invoke.getArgs().get("key") as String
        store.delete(key)
        invoke.resolve()
    }

    @Command
    fun clipboardText(invoke: Invoke) {
        activity.runOnUiThread {
            complete(invoke) {
                val clipboard = checkNotNull(activity.getSystemService(ClipboardManager::class.java))
                val clip = clipboard.primaryClip
                val text = if (clip != null && clip.itemCount > 0) {
                    val item = clip.getItemAt(0)
                    if (item.uri == null && item.intent == null) {
                        item.text?.takeIf { it.length in 1..8192 }?.toString()
                    } else {
                        null
                    }
                } else {
                    null
                }
                resolveValue(invoke, text)
            }
        }
    }

    @Command
    fun importDocument(invoke: Invoke) = runDocumentCommand(invoke) {
        val args = invoke.getArgs()
        val bytes = documents.importDocument(args.getString("uri"), args.getString("path"))
        invoke.resolve(JSObject().put("bytes", bytes))
    }

    @Command
    fun exportDocument(invoke: Invoke) = runDocumentCommand(invoke) {
        val args = invoke.getArgs()
        documents.exportDocument(args.getString("path"), args.getString("uri"))
        invoke.resolve()
    }

    @Command
    fun openDocument(invoke: Invoke) {
        activity.runOnUiThread {
            complete(invoke) {
                val opened = openFile(activity, invoke.getArgs().getString("path"))
                invoke.resolve(JSObject().put("opened", opened))
            }
        }
    }

    private fun runStoreCommand(invoke: Invoke, action: () -> Unit) {
        secretExecutor.execute { complete(invoke, action) }
    }

    private fun runDocumentCommand(invoke: Invoke, action: () -> Unit) {
        documentExecutor.execute { complete(invoke, action) }
    }

    private fun complete(invoke: Invoke, action: () -> Unit) {
        try {
            action()
        } catch (_: Exception) {
            // Passing an exception to Invoke.reject would log it.
            invoke.reject("Android platform service is unavailable", "UNAVAILABLE")
        }
    }

    private fun resolveValue(invoke: Invoke, value: String?) {
        invoke.resolve(JSObject().put("value", value ?: JSONObject.NULL))
    }

    private companion object {
        // Serialize alias creation and preference commits across plugin instances,
        // keeping KeyStore calls and disk writes off the Android UI thread.
        val secretExecutor = Executors.newSingleThreadExecutor()
        val documentExecutor = Executors.newSingleThreadExecutor()
    }
}
