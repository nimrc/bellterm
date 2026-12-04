package app.bellterm.core

import org.json.JSONObject
import org.junit.Assert.assertEquals
import org.junit.Test

class AuthPromptTest {
    @Test
    fun aHostsQuestionCarriesItsWordsAndWhetherTheAnswerEchoes() {
        val prompt = Connection.AuthPrompt.parse(
            JSONObject(
                """{"type":"auth_prompt","id":3,"hop":1,"host":"box:22","name":"","instructions":"Open your authenticator",
                    "prompt":"Verification code:","echo":false}""",
            ),
        )
        assertEquals(
            Connection.AuthPrompt(
                id = 3,
                hop = 1,
                host = "box:22",
                name = "",
                instructions = "Open your authenticator",
                text = "Verification code:",
                echo = false,
            ),
            prompt,
        )
    }
}
