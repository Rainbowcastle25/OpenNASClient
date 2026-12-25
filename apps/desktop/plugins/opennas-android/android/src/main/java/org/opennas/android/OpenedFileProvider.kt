package org.opennas.android

import android.app.Activity
import android.content.ActivityNotFoundException
import android.content.Intent
import android.webkit.MimeTypeMap
import androidx.core.content.FileProvider
import java.io.File

/** Serves only `cache/opened/`, and only to an app that was granted one file. */
class OpenedFileProvider : FileProvider()

/** Shows a file in another app. Returns false when no app can open it. */
internal fun openFile(activity: Activity, path: String): Boolean {
    val file = File(path)
    require(file.isAbsolute && file.isFile)
    // Throws for any file outside the provider's directory.
    val uri = FileProvider.getUriForFile(activity, "${activity.packageName}.opened", file)
    val type = MimeTypeMap.getSingleton().getMimeTypeFromExtension(file.extension.lowercase())
    val view = Intent(Intent.ACTION_VIEW)
        .setDataAndType(uri, type ?: "application/octet-stream")
        .addFlags(Intent.FLAG_GRANT_READ_URI_PERMISSION)
    return try {
        activity.startActivity(view)
        true
    } catch (_: ActivityNotFoundException) {
        false
    }
}
