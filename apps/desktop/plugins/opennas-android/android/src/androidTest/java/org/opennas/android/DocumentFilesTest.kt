package org.opennas.android

import android.content.res.AssetFileDescriptor
import android.os.ParcelFileDescriptor
import android.system.Os
import android.system.OsConstants
import androidx.test.platform.app.InstrumentationRegistry
import java.io.ByteArrayOutputStream
import java.io.File
import java.io.IOException
import org.junit.Assert.assertEquals
import org.junit.Assert.assertTrue
import org.junit.Assert.fail
import org.junit.Test

class DocumentFilesTest {
    @Test
    fun boundedFileSeeksToZeroEvenIfCursorIsPastIt() {
        val cache = InstrumentationRegistry.getInstrumentation().targetContext.cacheDir
        val file = File.createTempFile("asset", ".bin", cache)
        try {
            file.writeText("AAAABBBB")
            val descriptor = ParcelFileDescriptor.open(file, ParcelFileDescriptor.MODE_READ_ONLY)
            Os.lseek(descriptor.fileDescriptor, 4, OsConstants.SEEK_SET)
            val copied = ByteArrayOutputStream()
            val count = readAsset(AssetFileDescriptor(descriptor, 0, 4)) { bytes, size ->
                copied.write(bytes, 0, size)
            }
            assertEquals(4L, count)
            assertEquals("AAAA", copied.toString(Charsets.UTF_8.name()))
        } finally {
            file.delete()
        }
    }

    @Test
    fun boundedPipeDiscardsThePrefixAndReadsTheSlice() {
        val (reader, writer) = ParcelFileDescriptor.createReliablePipe()
        ParcelFileDescriptor.AutoCloseOutputStream(writer).use { it.write("prefixpayload".toByteArray()) }
        val copied = ByteArrayOutputStream()
        val count = readAsset(AssetFileDescriptor(reader, 6, 7)) { bytes, size -> copied.write(bytes, 0, size) }
        assertEquals(7L, count)
        assertEquals("payload", copied.toString(Charsets.UTF_8.name()))
    }

    @Test
    fun exportReadbackRejectsAnErrorAfterMatchingBytes() {
        val payload = "payload".toByteArray()
        val (reader, writer) = ParcelFileDescriptor.createReliablePipe()
        assertEquals(payload.size, Os.write(writer.fileDescriptor, payload, 0, payload.size))
        writer.closeWithError("test provider failed")

        try {
            verifyAsset(AssetFileDescriptor(reader, 0, payload.size.toLong()), payload.inputStream())
            fail("Readback accepted a provider error")
        } catch (error: IOException) {
            assertTrue(error.message.orEmpty().contains("test provider failed"))
        }
    }
}
