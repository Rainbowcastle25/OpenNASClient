package org.opennas.android

import android.content.ContentResolver
import android.content.Context
import android.content.res.AssetFileDescriptor
import android.net.Uri
import android.os.ParcelFileDescriptor
import android.system.ErrnoException
import android.system.Os
import android.system.OsConstants
import java.io.EOFException
import java.io.File
import java.io.FileOutputStream
import java.io.InputStream

internal class DocumentFiles(private val context: Context) {
    fun importDocument(uri: String, path: String): Long {
        val document = contentUri(uri)
        val destination = privateFile(path)
        check(destination.createNewFile())
        try {
            val resolver = context.contentResolver
            return FileOutputStream(destination).use { output ->
                val descriptor = checkNotNull(resolver.openAssetFileDescriptor(document, "r"))
                val copied = readAsset(descriptor) { bytes, count ->
                    output.write(bytes, 0, count)
                }
                output.fd.sync()
                copied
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
        source.inputStream().use { expected ->
            val descriptor = checkNotNull(context.contentResolver.openAssetFileDescriptor(document, "r"))
            verifyAsset(descriptor, expected)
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

internal fun verifyAsset(descriptor: AssetFileDescriptor, expected: InputStream) {
    val expectedBytes = ByteArray(DEFAULT_BUFFER_SIZE)
    readAsset(descriptor) { actual, count ->
        readExactly(expected, expectedBytes, count)
        for (i in 0 until count) check(actual[i] == expectedBytes[i])
    }
    check(expected.read() < 0)
}

internal fun readAsset(descriptor: AssetFileDescriptor, consume: (ByteArray, Int) -> Unit): Long {
    val parcel = descriptor.parcelFileDescriptor
    // The framework's bounded stream narrows lengths on Android 11–14 and can
    // return synthetic EOF before a reliable pipe reports its terminal status.
    return ParcelFileDescriptor.AutoCloseInputStream(parcel).use { input ->
        val length = descriptor.declaredLength
        val start = descriptor.startOffset
        require(start >= 0 && (length >= 0 || length == AssetFileDescriptor.UNKNOWN_LENGTH))
        val bounded = length != AssetFileDescriptor.UNKNOWN_LENGTH
        val buffer = ByteArray(DEFAULT_BUFFER_SIZE)
        val streamSlice = bounded && !seekToAssetStart(input, start)
        if (streamSlice) {
            var remaining = start
            while (remaining > 0) {
                val count = minOf(remaining, buffer.size.toLong()).toInt()
                readExactly(input, buffer, count)
                remaining -= count
            }
        }

        var read = 0L
        while (!bounded || read < length) {
            val limit = if (bounded) minOf(length - read, buffer.size.toLong()).toInt() else buffer.size
            val count = input.read(buffer, 0, limit)
            if (count < 0) {
                if (bounded) throw EOFException()
                break
            }
            consume(buffer, count)
            read += count
        }
        if (streamSlice) check(input.read() < 0)
        if (parcel.canDetectErrors()) parcel.checkError()
        read
    }
}

private fun seekToAssetStart(input: ParcelFileDescriptor.AutoCloseInputStream, start: Long): Boolean =
    try {
        Os.lseek(input.fd, start, OsConstants.SEEK_SET)
        true
    } catch (error: ErrnoException) {
        if (error.errno != OsConstants.ESPIPE) throw error
        false
    }

// InputStream.readNBytes needs API 33, while the app supports API 30.
private fun readExactly(input: InputStream, buffer: ByteArray, count: Int) {
    var total = 0
    while (total < count) {
        val read = input.read(buffer, total, count - total)
        if (read < 0) throw EOFException()
        total += read
    }
}
