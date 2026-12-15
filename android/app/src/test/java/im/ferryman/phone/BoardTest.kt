package im.ferryman.phone

import org.json.JSONArray
import org.json.JSONObject
import org.junit.Assert.assertEquals
import org.junit.Assert.assertNull
import org.junit.Assert.assertTrue
import org.junit.Assert.fail
import org.junit.Rule
import org.junit.Test
import org.junit.rules.TemporaryFolder
import java.io.IOException
import java.time.LocalDate

class BoardTest {
    @get:Rule val tmp = TemporaryFolder()

    private val cols = listOf("Waiting on you", "Doing", "Next", "Ideas", "Done")

    private fun answer(vararg placed: Pair<String, List<String>>) = JSONObject()
        .put("columns", JSONArray(cols))
        .put("cards", JSONArray(placed.flatMap { (col, ids) ->
            ids.mapIndexed { n, id ->
                JSONObject().put("id", id).put("project", id.uppercase()).put("title", "M1a Do $id").put("column", col)
                    .put("pct", JSONObject.NULL).put("target", JSONObject.NULL).put("suggested_rank", 10 - n)
            }
        }))

    /** A stand-in computer that keeps whatever order it is given. */
    private inner class Computer(var board: JSONObject) {
        var up = true
        var puts = 0
        fun get(): JSONObject = if (up) board else throw IOException("away")
        fun put(o: Order): JSONObject {
            if (!up) throw IOException("away")
            puts++
            board = answer(*o.entries.map { it.key to it.value }.toTypedArray())
            return board
        }
        fun order() = Board.parse(board).order
    }

    private fun BoardStore.sync(c: Computer) = sync(c::get, c::put)

    @Test
    fun readsTheServersCards() {
        val b = Board.parse(answer("Doing" to listOf("a")))
        assertEquals(cols, b.order.keys.toList())
        val a = b.cards.getValue("a")
        assertEquals("Do a", a.says)
        assertNull(a.pct)
        assertEquals("", a.target)
        assertEquals("build", a.kind)
    }

    @Test
    fun aLawCardSaysNothingButItsProject() {
        val o = JSONObject().put("columns", JSONArray(cols)).put("cards", JSONArray(listOf(
            JSONObject().put("id", "l").put("project", "SAM legal").put("title", "t").put("ask", "secret").put("column", "Doing").put("walled", true))))
        assertEquals("Law project: kept private", Board.parse(o).cards.getValue("l").says)
    }

    @Test
    fun movesWithinAndBetweenColumns() {
        val b = Board.parse(answer("Doing" to listOf("a", "b", "c"), "Next" to listOf("n")))
        assertEquals(listOf("b", "c", "a"), b.with(listOf(Change.Move("a", "Doing", "c", null))).order["Doing"])
        assertEquals(listOf("c", "a", "b"), b.with(listOf(Change.Move("c", "Doing", null, "a"))).order["Doing"])
        val o = b.with(listOf(Change.Move("b", "Next", "n", null))).order
        assertEquals(listOf("a", "c"), o["Doing"])
        assertEquals(listOf("n", "b"), o["Next"])
        // Into an empty column.
        assertEquals(listOf("a"), b.with(listOf(Change.Move("a", "Ideas", null, null))).order["Ideas"])
    }

    @Test
    fun aMoveAppliedTwiceIsTheSameAndUndoPutsItBack() {
        val b = Board.parse(answer("Doing" to listOf("a", "b", "c"), "Next" to listOf("n")))
        val move = Change.Move("b", "Next", null, "n")
        val once = b.with(listOf(move))
        assertEquals(once.order, once.with(listOf(move)).order)
        assertEquals(b.order, once.with(listOf(b.whereIs("b"))).order)
    }

    @Test
    fun aiOrderSortsEachColumnAndUndoRestoresIt() {
        val b = Board.parse(answer("Doing" to listOf("a", "b", "c")))
        val ai = b.with(listOf(b.aiOrder()))
        assertEquals(listOf("c", "b", "a"), ai.order["Doing"])
        assertEquals(b.order, ai.with(listOf(Change.Whole(b.order))).order)
    }

    @Test
    fun aChangeNamingAGoneCardOrColumnDoesNothing() {
        val b = Board.parse(answer("Doing" to listOf("a")))
        assertEquals(b.order, b.with(listOf(Change.Move("gone", "Next", null, null), Change.Move("a", "Nowhere", null, null))).order)
        // A whole order drops gone cards and keeps ones it never saw.
        val o = b.with(listOf(Change.Whole(mapOf("Doing" to listOf("gone"))))).order
        assertEquals(listOf("a"), o["Doing"])
    }

    @Test
    fun offlineMovesWaitSurviveARestartAndKeepWhatWasDraggedOnThePc() {
        val pc = Computer(answer("Doing" to listOf("a", "b", "c"), "Next" to listOf("n")))
        BoardStore(tmp.root).sync(pc)
        pc.up = false
        val phone = BoardStore(tmp.root)
        phone.add(Change.Move("c", "Doing", null, "a"))
        try { phone.sync(pc); fail("the computer is away") } catch (e: IOException) { }
        // The saved copy still shows Josh's move.
        assertEquals(listOf("c", "a", "b"), phone.last()!!.with(phone.changes()).order["Doing"])

        // Meanwhile he moves b on the PC; then the app starts again with the computer back.
        pc.up = true
        pc.put(Board.parse(pc.board).with(listOf(Change.Move("b", "Next", "n", null))).order)
        val again = BoardStore(tmp.root)
        assertEquals(1, again.changes().size)
        again.sync(pc)
        assertEquals(listOf("c", "a"), pc.order()["Doing"])
        assertEquals(listOf("n", "b"), pc.order()["Next"])
        assertTrue(again.changes().isEmpty())
        // Nothing waiting: nothing written.
        val puts = pc.puts
        again.sync(pc)
        assertEquals(puts, pc.puts)
    }

    @Test
    fun aMoveMadeWhileSavingIsNotLost() {
        val pc = Computer(answer("Doing" to listOf("a", "b", "c")))
        val s = BoardStore(tmp.root)
        s.add(Change.Move("c", "Doing", null, "a"))
        val shown = s.sync(pc::get) { o -> s.add(Change.Move("b", "Next", null, null)); pc.put(o) }
        assertEquals(listOf("b"), shown.order["Next"])
        assertEquals(1, s.changes().size)
        s.sync(pc)
        assertEquals(listOf("b"), pc.order()["Next"])
    }

    @Test
    fun aRefusedOrderIsDroppedButAComputersTroubleIsNot() {
        val pc = Computer(answer("Doing" to listOf("a", "b")))
        val s = BoardStore(tmp.root)
        s.add(Change.Move("b", "Doing", null, "a"))
        try { s.sync(pc::get) { throw Api.Refused(503, "busy") }; fail() } catch (e: Api.Refused) { }
        assertEquals(1, s.changes().size)
        try { s.sync(pc::get) { throw Api.Refused(400, "no") }; fail() } catch (e: Api.Refused) { }
        assertTrue(s.changes().isEmpty())
    }

    @Test
    fun wholeOrdersAreKeptToo() {
        val s = BoardStore(tmp.root)
        val all = Change.Whole(mapOf("Doing" to listOf("b", "a")))
        s.add(all)
        s.add(Change.Move("a", "Next", null, null))
        assertEquals(listOf(all, Change.Move("a", "Next", null, null)), BoardStore(tmp.root).changes())
    }

    @Test
    fun dueIsCalm() {
        val c = Board.parse(answer("Doing" to listOf("a"))).cards.getValue("a").copy(target = "2026-12-09")
        val today = LocalDate.of(2026, 12, 15)
        assertEquals("was due Dec 9", c.due("Doing", today))
        assertEquals("", c.due("Ideas", today))
        assertEquals("", c.due("Done", today))
        assertEquals("due Dec 16", c.copy(target = "2026-12-16").due("Ideas", today))
        assertEquals("", c.copy(target = "").due("Doing", today))
    }
}
