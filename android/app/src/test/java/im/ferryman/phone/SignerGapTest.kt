package im.ferryman.phone

import org.json.JSONObject
import org.junit.Assert.assertEquals
import org.junit.Test

class SignerGapTest {
    private fun gap(json: String) = signerGap(JSONObject(json))

    @Test
    fun asksOnlyForWhatIsMissing() {
        assertEquals(SignerGap(renew = true, keep = true), gap("""{"is_master":true,"phone_due":true,"available":true,"on":false}"""))
        assertEquals(SignerGap(), gap("""{"is_master":true,"phone_due":false,"available":true,"on":true}"""))
        assertEquals(SignerGap(), gap("""{"is_master":true,"available":false,"on":false}"""))
        assertEquals(SignerGap(), gap("""{"is_master":false,"phone_due":true,"available":true,"on":false}"""))
    }
}
