package im.ferryman.phone

import org.junit.Assert.assertEquals
import org.junit.Test

class GroupTest {
    private val ab = listOf("Approve", "Decline")
    private fun policy(project: String) = Item(
        project, "policy-change-9a20ce332d04",
        "Change the engine policy of $project: let subscription engines do plan, build, review and chore work.",
        "Approve: they do. Decline: nothing changes in $project.", ab, "policy-change",
    )

    @Test
    fun onlyAnotherToolsConfirmationIsPhoneOnly() {
        assertEquals(true, Item("ferryman", "confirm-steward-20260101-000000-abcdef", "Say hello", "", ab).phoneOnly)
        assertEquals(false, policy("hone").phoneOnly)
    }

    @Test
    fun sameActionAcrossProjectsIsOneCard() {
        val cards = Groups.group(listOf(policy("idle-ish"), policy("ferryman"), policy("hone")))
        assertEquals(1, cards.size)
        assertEquals(listOf("idle-ish", "ferryman", "hone"), cards[0].map { it.project })
        val m = Groups.merged(cards[0])
        assertEquals("Change the engine policy for all 3 projects: let subscription engines do plan, build, review and chore work.", m.title)
        assertEquals("Approve: they do. Decline: nothing changes for all 3 projects.", m.why)
        assertEquals("3 projects", m.who)
        assertEquals("Change the engine policy", Groups.action(cards[0]))
    }

    @Test
    fun differentTextKindOrOptionsStayApart() {
        val other = policy("hone").copy(title = "Change the engine policy of hone: let local engines do review work.")
        val options = policy("brook").copy(options = listOf("Approve", "Decline", "Send back"))
        val kind = policy("tidal").copy(kind = "seat")
        val cards = Groups.group(listOf(policy("idle-ish"), other, options, kind, policy("ferryman")))
        assertEquals(listOf(2, 1, 1, 1), cards.map { it.size })
        assertEquals(listOf("idle-ish", "ferryman"), cards[0].map { it.project })
    }

    @Test
    fun singlesStaySingle() {
        val a = Item("idle-ish", "q1", "Merge the dashboard fix?", "", ab)
        val b = Item("hone", "q2", "Publish the post?", "", ab)
        val cards = Groups.group(listOf(a, b))
        assertEquals(listOf(listOf(a), listOf(b)), cards)
        assertEquals(a, Groups.merged(cards[0]))
    }

    @Test
    fun aProjectNameInsideAnotherWordIsLeftAlone() {
        // "idle" must not match inside "idle-ish": both texts stay as written, so they group.
        val x = Item("idle", "q", "Restart idle-ish now?", "", ab)
        val y = Item("hone", "q", "Restart idle-ish now?", "", ab)
        assertEquals(1, Groups.group(listOf(x, y)).size)
        assertEquals("Restart all 2 projects now?", Groups.merged(listOf(Item("idle", "q", "Restart idle now?", "", ab), Item("hone", "q", "Restart hone now?", "", ab))).title)
    }
}
