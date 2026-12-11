package org.opennas.android

import android.content.ContentResolver
import android.content.Context
import android.content.res.AssetFileDescriptor
import android.net.Uri
import android.os.ParcelFileDescriptor
import android.system.Os
import android.system.OsConstants
import java.io.EOFException
import java.io.File
import java.io.FileOutputStream

internal class DocumentFiles(private val context: Context) {
    fun importDocument(uri: String, path: String): Long {
        val document = contentUri(uri)
        val destination = privateFile(path)
        check(destination.createNewFile())
        try {
            val resolver = context.contentResolver
            return checkNotNull(resolver.openAssetFileDescriptor(document, "r")).use { descriptor ->
                descriptor.createInputStream().use { input ->
                    FileOutputStream(destination).use { output ->
                        val length = descriptor.declaredLength
                        val copied = if (length == AssetFileDescriptor.UNKNOWN_LENGTH) {
                            input.copyTo(output)
                        } else {
                            require(length >= 0)
                            val buffer = ByteArray(DEFAULT_BUFFER_SIZE)
                            var remaining = length
                            while (remaining > 0) {
                                val count = input.read(buffer, 0, minOf(remaining, buffer.size.toLong()).toInt())
                                if (count < 0) throw EOFException()
                                output.write(buffer, 0, count)
                                remaining -= count
                            }
                            length
                        }
                        output.fd.sync()
                        val parcel = descriptor.parcelFileDescriptor
                        // A bounded stream can finish without reading EOF, where Android checks pipe errors.
                        if (parcel.canDetectErrors()) parcel.checkError()
                        copied
                    }
                }
            }
        } catch (error: Exception) {
            destination.delete()
            throw error
        }
    }

    fun exportDocument(path: String, uri: String) {
        val document = contentUri(uri)
        val source = privateFile(path)
        // ACTION_CREATE_DOCUMENT can return a replacement URI with no ownership marker.
        // Keep the picker destination on failure so an existing document cannot be deleted.
        source.inputStream().use { input ->
            val parcel = checkNotNull(context.contentResolver.openFileDescriptor(document, "wt"))
            ParcelFileDescriptor.AutoCloseOutputStream(parcel).use { output ->
                input.copyTo(output)
                output.flush()
                if (OsConstants.S_ISREG(Os.fstat(output.fd).st_mode)) output.fd.sync()
                if (parcel.canDetectErrors()) parcel.checkError()
            }
        }
    }

    private fun privateFile(path: String): File {
        val file = File(path)
        val root = context.dataDir.canonicalPath
        require(file.isAbsolute && file.canonicalPath.startsWith(root + File.separator))
        return file
    }

    private fun contentUri(value: String): Uri = Uri.parse(value).also {
        require(it.scheme == ContentResolver.SCHEME_CONTENT && !it.authority.isNullOrEmpty())
    }
}
