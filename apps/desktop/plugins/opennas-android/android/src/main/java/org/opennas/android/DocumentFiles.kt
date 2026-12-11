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
                val start = descriptor.startOffset
                val length = descriptor.declaredLength
                // Read the descriptor directly instead of createInputStream(), which
                // narrows lengths to Int on Android 11-14. AutoCloseInputStream reports
                // a reliable pipe's error status when it reads EOF.
                ParcelFileDescriptor.AutoCloseInputStream(descriptor.parcelFileDescriptor).use { input ->
                    if (start > 0) input.channel.position(start)
                    FileOutputStream(destination).use { output ->
                        val buffer = ByteArray(DEFAULT_BUFFER_SIZE)
                        var copied = 0L
                        if (length == AssetFileDescriptor.UNKNOWN_LENGTH) {
                            while (true) {
                                val count = input.read(buffer)
                                if (count < 0) break
                                output.write(buffer, 0, count)
                                copied += count
                            }
                        } else {
                            require(length >= 0)
                            while (copied < length) {
                                val count = input.read(buffer, 0, minOf(length - copied, buffer.size.toLong()).toInt())
                                if (count < 0) throw EOFException()
                                output.write(buffer, 0, count)
                                copied += count
                            }
                            // A slice of a seekable file ends at its declared length. A pipe
                            // must also reach EOF, so a late provider error is observed.
                            if (start == 0L && !isSeekable(input)) check(input.read() < 0)
                        }
                        output.fd.sync()
                        val parcel = descriptor.parcelFileDescriptor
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
        // A provider can accept the whole stream and still fail to persist it after
        // EOF. Only report success when the saved document reads back identically.
        check(sameContent(source, document))
    }

    private fun sameContent(source: File, document: Uri): Boolean =
        source.inputStream().use { expected ->
            checkNotNull(context.contentResolver.openInputStream(document)).use { actual ->
                val a = ByteArray(DEFAULT_BUFFER_SIZE)
                val b = ByteArray(DEFAULT_BUFFER_SIZE)
                while (true) {
                    val count = readFully(expected, a)
                    if (readFully(actual, b, count) != count) return false
                    for (i in 0 until count) if (a[i] != b[i]) return false
                    if (count < a.size) return actual.read() < 0
                }
                @Suppress("UNREACHABLE_CODE")
                false
            }
        }

    // InputStream.readNBytes needs API 33; minSdk is 30.
    private fun readFully(input: java.io.InputStream, buffer: ByteArray, limit: Int = buffer.size): Int {
        var total = 0
        while (total < limit) {
            val count = input.read(buffer, total, limit - total)
            if (count < 0) break
            total += count
        }
        return total
    }

    private fun isSeekable(input: ParcelFileDescriptor.AutoCloseInputStream): Boolean =
        OsConstants.S_ISREG(Os.fstat(input.fd).st_mode)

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
