package app.bellterm.core

import java.nio.ByteBuffer
import java.nio.ByteOrder

/** A frame read back from libghostty, as packed by `render.rs`. */
class RenderFrame(
    val cols: Int,
    val rows: Int,
    val cursor: Cursor,
    val foreground: Int,
    val background: Int,
    val cursorColor: Int,
    val popup: CellRect?,
    val panes: List<PaneArea>,
    val splits: List<Split>,
    val runs: List<Run>,
) {
    data class Cursor(val x: Int, val y: Int, val visible: Boolean, val shape: Int)

    data class CellRect(val x: Int, val y: Int, val width: Int, val height: Int) {
        fun contains(column: Int, row: Int) =
            column >= x && column < x + width && row >= y && row < y + height
    }

    /**
     * Where a pane's viewport sits in its scrollback, in rows. The scrollback
     * row at the top of the viewport is [maxOffsetFromBottom] minus
     * [offsetFromBottom]: `pane.copy_search` answers in scrollback rows, and
     * `pane.scroll` takes a new offset from the bottom.
     */
    data class Scroll(val offsetFromBottom: Long, val maxOffsetFromBottom: Long, val viewportRows: Long)

    /** [contentRevision] is what a request about the pane's content, as `pane.copy_search`, has to name. */
    data class PaneArea(
        val id: String,
        val rect: CellRect,
        val focused: Boolean,
        val mouseReporting: Boolean,
        val alternateScreen: Boolean,
        val contentRevision: Long,
        val scroll: Scroll?,
    )

    /**
     * The divider between the two parts of a split, for resizing it:
     * `layout.set_split_ratio` takes [path] and, as its ratio, how far along
     * [area] the second part should begin. The parts are side by side, the
     * second starting at column [position], unless [down], when it starts at
     * row [position]. [handle] is the cells around the divider that take hold
     * of it.
     */
    data class Split(
        val path: List<Boolean>,
        val down: Boolean,
        val position: Int,
        val area: CellRect,
        val handle: CellRect,
    )

    class Run(
        val row: Int,
        val col: Int,
        val cells: Int,
        val flags: Int,
        val fg: Int,
        val bg: Int,
        val text: String,
    ) {
        fun has(flag: Int) = flags and flag != 0
    }

    fun paneAt(column: Int, row: Int): PaneArea? = panes.firstOrNull { it.rect.contains(column, row) }

    companion object {
        const val FORMAT_VERSION = 2

        const val BOLD = 1
        const val ITALIC = 2
        const val UNDERLINE = 4
        const val STRIKETHROUGH = 8
        const val FAINT = 16
        const val WIDE = 32
        const val INVISIBLE = 64
        const val BACKGROUND = 128
        const val ASCII = 256

        const val CURSOR_BLOCK = 0
        const val CURSOR_BAR = 1
        const val CURSOR_UNDERLINE = 2
        const val CURSOR_HOLLOW = 3

        fun parse(bytes: ByteArray): RenderFrame? {
            val buf = ByteBuffer.wrap(bytes).order(ByteOrder.LITTLE_ENDIAN)
            if (buf.int != FORMAT_VERSION) return null
            val cols = buf.u16()
            val rows = buf.u16()
            val cursor = Cursor(buf.u16(), buf.u16(), buf.get().toInt() != 0, buf.get().toInt())
            val foreground = buf.int
            val background = buf.int
            val cursorColor = buf.int
            val popup = if (buf.get().toInt() != 0) buf.rect() else null
            val panes = List(buf.u16()) {
                val rect = buf.rect()
                val bits = buf.get().toInt()
                val revision = buf.long
                val scroll = if (bits and 8 != 0) Scroll(buf.u32(), buf.u32(), buf.u32()) else null
                PaneArea(buf.str(), rect, bits and 1 != 0, bits and 2 != 0, bits and 4 != 0, revision, scroll)
            }
            val splits = List(buf.u16()) {
                val down = buf.get().toInt() != 0
                val position = buf.u16()
                val area = buf.rect()
                val handle = buf.rect()
                Split(List(buf.get().toInt() and 0xff) { buf.get().toInt() != 0 }, down, position, area, handle)
            }
            val runs = List(buf.int) {
                Run(buf.u16(), buf.u16(), buf.u16(), buf.u16(), buf.int, buf.int, buf.str())
            }
            return RenderFrame(cols, rows, cursor, foreground, background, cursorColor, popup, panes, splits, runs)
        }

        private fun ByteBuffer.u16() = short.toInt() and 0xffff

        private fun ByteBuffer.u32() = int.toLong() and 0xffffffffL

        private fun ByteBuffer.rect() = CellRect(u16(), u16(), u16(), u16())

        private fun ByteBuffer.str(): String {
            val bytes = ByteArray(u16())
            get(bytes)
            return String(bytes, Charsets.UTF_8)
        }
    }
}
