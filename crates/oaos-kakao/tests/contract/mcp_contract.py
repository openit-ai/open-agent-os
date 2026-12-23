"""MCP server contract (docs/spec/kakao-mcp.md). Black-box over stdio JSON-RPC against an isolated
relay; the same file runs against the Python server and `oaos-kakao mcp` (KAKAO_IMPL=python|rust).

"""
import json
import os
import subprocess
import tempfile
import time
import unittest
from pathlib import Path

from relay_harness import ROOT, Relay, impl, rust_bin

RUST = impl() == "rust"
rust_only = unittest.skipUnless(RUST, "defect fixed only in the Rust implementation (spec §5)")
KEY = "0|com.kakao.talk|2|%s|1"
TOOLS = ["status", "list_messages", "reply_message", "list_rooms", "get_transcript", "search_messages",
         "share_file", "post_to_room", "reply_result"]
KST_DAY = 1_794_841_200_000          # 2026-11-17 00:00 KST


class Mcp:
    def __init__(self, env, which=None):
        which = which or impl()
        if which == "python":
            command = [os.environ["KAKAO_MCP_PYTHON"], os.environ["KAKAO_MCP_PY"]]
        else:
            command = [rust_bin(), "mcp"]
        self.proc = subprocess.Popen(command, env=env, stdin=subprocess.PIPE, stdout=subprocess.PIPE,
                                     stderr=subprocess.DEVNULL)
        self.next_id = 0
        self.info = self.rpc("initialize", {"protocolVersion": "2025-06-18", "capabilities": {},
                                            "clientInfo": {"name": "contract", "version": "0"}})
        self.send({"jsonrpc": "2.0", "method": "notifications/initialized"})

    def send(self, message):
        self.proc.stdin.write((json.dumps(message, ensure_ascii=False) + "\n").encode())
        self.proc.stdin.flush()

    def rpc(self, method, params=None):
        self.next_id += 1
        message = {"jsonrpc": "2.0", "id": self.next_id, "method": method}
        if params is not None:
            message["params"] = params
        self.send(message)
        answer = json.loads(self.proc.stdout.readline())
        assert answer["id"] == self.next_id, answer
        return answer

    def raw_call(self, name, **arguments):
        return self.rpc("tools/call", {"name": name, "arguments": arguments})["result"]

    def call(self, name, **arguments):
        result = self.raw_call(name, **arguments)
        assert result["isError"] is False, result
        return json.loads(result["content"][0]["text"])

    def close(self):
        self.proc.stdin.close()
        try:
            self.proc.wait(timeout=5)
        except subprocess.TimeoutExpired:
            self.proc.kill()
            self.proc.wait()
        self.proc.stdout.close()


class Base(unittest.TestCase):
    POLICY = {"version": 1, "reply_enabled": True, "owner_names": ["이서연"], "chats": [
        {"device": "d", "room": "이서연·하준", "chat_id": "100", "allow_all_senders": True},
        {"device": "d", "room": "이서연", "chat_id": "200", "senders": ["이서연"], "reply": "mention"},
        {"device": "d", "room": "박지호", "chat_id": "300", "allow_all_senders": True},
        {"device": "d", "room": "이름방", "senders": ["철수"]}]}

    def setUp(self):
        self.tmp = tempfile.TemporaryDirectory()
        self.home = Path(self.tmp.name)
        self.relay = Relay(self.tmp.name, "rust").start()
        state = self.home / ".hermes" / "state"
        (state / "kakao-outbox").mkdir(parents=True)
        (self.home / ".hermes" / "SOUL.md").write_text("당신의 이름은 '코코'입니다.\n", encoding="utf-8")
        self.policy_path = state / "kakaotalk-policy.json"
        self.write_policy(self.POLICY)
        self.env = {"PATH": os.environ["PATH"], "HOME": str(self.home), "KAKAO_RELAY_KEY": self.relay.key,
                    "KAKAO_RELAY_URL": self.relay.url, "KAKAOTALK_POLICY": str(self.policy_path),
                    "KAKAOTALK_STATE": str(state / "kakaotalk-mcp"),
                    "KAKAO_SHARE_ROOT": str(self.home / "deliver" / "k"),
                    "KAKAO_SHARE_URL": "https://example.test/dl/k/"}
        self.mcp = Mcp(self.env)
        self.call = self.mcp.call

    def tearDown(self):
        self.mcp.close()
        self.relay.stop()
        self.tmp.cleanup()

    def write_policy(self, policy):
        self.policy_path.write_text(json.dumps(policy, ensure_ascii=False), encoding="utf-8")

    def notify(case, chat, sender, body, time_ms, **extra):
        payload = dict(package="com.kakao.talk", key=KEY % chat, body=body, time=time_ms, device="d", sender=sender,
                       room=sender)
        payload.update(extra)
        return case.relay.req("/api/kakao/notify", payload)[1]

    def deliver(self, command_id, result="intent_sent"):
        self.relay.req("/api/kakao/commands?device=d&wait=0")
        self.relay.req("/api/kakao/ack", dict(device="d", command_id=command_id, result=result))


class Protocol(Base):
    def test_initialize_and_tool_list(self):
        info = self.mcp.info["result"]
        self.assertEqual(info["protocolVersion"], "2025-06-18")
        self.assertEqual(info["serverInfo"]["name"], "kakaotalk")
        self.assertIn("tools", info["capabilities"])
        self.assertIn("reply_message", info["instructions"])
        tools = self.mcp.rpc("tools/list")["result"]["tools"]
        self.assertEqual([t["name"] for t in tools], TOOLS)
        expected = json.loads((ROOT / "crates/oaos-kakao/src/mcp_tools.json").read_text(encoding="utf-8"))
        self.assertEqual(tools, expected["tools"])
        self.assertEqual(info["instructions"], expected["instructions"])

    def test_ping_unknown_method_and_notifications(self):
        self.assertEqual(self.mcp.rpc("ping")["result"], {})
        error = self.mcp.rpc("bogus/method")["error"]
        self.assertEqual((error["code"], error["message"]), (-32601, "Method not found"))
        self.mcp.send({"jsonrpc": "2.0", "method": "notifications/cancelled", "params": {"requestId": 99}})
        self.assertEqual(self.mcp.rpc("ping")["result"], {})     # the notification produced no reply

    def test_tool_errors_are_reported_in_band(self):
        unknown = self.mcp.raw_call("nope")
        self.assertEqual((unknown["isError"], unknown["content"][0]["text"]), (True, "Unknown tool: nope"))
        bad = self.mcp.raw_call("list_messages", since="x")
        self.assertTrue(bad["isError"])
        self.assertTrue(bad["content"][0]["text"].startswith("Error executing tool list_messages: 1 validation error"))
        missing = self.mcp.raw_call("reply_result")
        self.assertTrue(missing["isError"])
        self.assertEqual(self.call("list_messages", since="0", limit="5")["ok"], True)   # numeric strings are accepted

    def test_result_text_is_pretty_json_with_raw_korean(self):
        self.notify("100", "하준", "안녕하세요", KST_DAY)
        text = self.mcp.raw_call("list_messages")["content"][0]["text"]
        self.assertIn("안녕하세요", text)
        self.assertTrue(text.startswith('{\n  "ok": true,\n  "messages": [\n    {\n      "id": 1,'))


class Reading(Base):
    def test_status_reports_relay_and_policy(self):
        self.notify("100", "하준", "a", 1)
        self.assertEqual(self.call("status"), {
            "ok": True, "relay": {"ok": True, "status": "up", "message_count": 1, "pending_commands": 0},
            "policy": {"configured_chats": 4, "reply_enabled": True},
            "coverage": "official_app_notifications_only", "history_complete": False})

    def test_missing_or_invalid_policy_blocks_everything(self):
        self.notify("100", "하준", "a", 1)
        self.policy_path.unlink()
        status = self.call("status")
        self.assertEqual(status["policy"], {"configured_chats": 0, "reply_enabled": False, "error": "policy_file_missing"})
        self.assertEqual(self.call("list_messages"), {"ok": True, "messages": [], "next_since": 0, "has_more": False,
                                                       "policy_blocked": True, "history_complete": False})
        self.assertEqual(self.call("list_rooms")["rooms"], [])
        for broken in ('{"version": 2, "chats": []}', "{not json", '{"version": 1, "chats": [{"device": "*", "room": "a", "senders": ["b"]}]}'):
            self.policy_path.write_text(broken)
            policy = self.call("status")["policy"]
            self.assertEqual(policy["configured_chats"], 0)
            self.assertTrue(policy["error"].startswith("policy_invalid: "), policy)
            self.assertTrue(self.call("list_messages")["policy_blocked"])

    def test_list_messages_filters_by_allowlist_and_advances_the_cursor(self):
        self.notify("100", "하준", "단톡 글", KST_DAY, sender_key="u1", group=True)
        self.notify("200", "모르는사람", "허용 안 된 화자", KST_DAY + 1)
        self.notify("200", "이서연", "허용된 화자", KST_DAY + 2)
        self.notify("999", "외부인", "등록 안 된 방", KST_DAY + 3)
        self.relay.req("/api/kakao/notify", dict(package="com.kakao.talk", key="plain-key", body="이름으로 허용",
                                                 time=KST_DAY + 4, device="d", sender="철수", room="이름방"))
        self.notify("100", "하준", "다른 기기", KST_DAY + 5, device="other")
        result = self.call("list_messages")
        self.assertEqual([(m["id"], m["body"]) for m in result["messages"]],
                         [(1, "단톡 글"), (3, "허용된 화자"), (5, "이름으로 허용")])
        first = result["messages"][0]
        self.assertEqual(list(first), ["id", "device", "key", "sender", "room", "body", "time", "received_at",
                                       "truncated", "chat_id", "sender_key", "is_self", "is_group"])
        self.assertEqual((first["chat_id"], first["sender_key"], first["is_self"], first["is_group"], first["truncated"]),
                         ("100", "u1", False, True, False))
        self.assertNotIn("chat_id", result["messages"][2])
        self.assertEqual((result["next_since"], result["has_more"], result["malformed_skipped"]), (6, False, 0))
        page = self.call("list_messages", since=1, limit=2)
        self.assertEqual(([m["id"] for m in page["messages"]], page["next_since"], page["has_more"]), ([3], 3, True))
        for bad in (dict(since=-1), dict(limit=0), dict(limit=201)):
            error = self.call("list_messages", **bad)
            self.assertEqual((error["ok"], error["error"]["code"]), (False, "invalid_argument"), bad)

    def test_list_rooms(self):
        self.assertEqual(self.call("list_rooms"), {"ok": True, "rooms": [
            {"device": "d", "room": "이서연·하준", "chat_id": "100", "speakers": "all", "auto_reply": "all"},
            {"device": "d", "room": "이서연", "chat_id": "200", "speakers": ["이서연"], "auto_reply": "mention"},
            {"device": "d", "room": "박지호", "chat_id": "300", "speakers": "all", "auto_reply": "all"},
            {"device": "d", "room": "이름방", "chat_id": None, "speakers": ["철수"], "auto_reply": "all"}],
            "coverage": "official_app_notifications_only"})
        self.write_policy(dict(self.POLICY, reply_enabled=False))
        self.assertEqual({r["auto_reply"] for r in self.call("list_rooms")["rooms"]}, {"off"})

    def test_transcript_is_room_scoped_ordered_and_labels_speakers(self):
        self.notify("100", "하준", "늦게 도착한 앞 글", KST_DAY + 9 * 3600_000 + 60_000)
        self.notify("100", "이서연", "먼저 온 글", KST_DAY + 9 * 3600_000)
        self.notify("100", "나", "에이전트 답", KST_DAY + 9 * 3600_000 + 120_000, self=True)
        m4 = self.notify("100", "하준", "사진을 보냈습니다.", KST_DAY + 33 * 3600_000 + 5 * 60_000)
        self.relay.req("/api/kakao/annotate", dict(message_id=m4["id"], kind="image", path="/m/a.jpg"))
        self.relay.req("/api/kakao/annotate", dict(message_id=m4["id"], kind="image_text", path="/m/a.jpg",
                                                   text="강아지\n두 마리"))
        self.notify("200", "이서연", "다른 방", KST_DAY + 9 * 3600_000)
        result = self.call("get_transcript", room="이서연·하준", start="2026-11-17", end="2026-11-19")
        self.assertEqual((result["ok"], result["room"], result["chat_id"], result["agent_name"]),
                         (True, "이서연·하준", "100", "코코"))
        self.assertEqual((result["start_ms"], result["end_ms"], result["message_count"]),
                         (KST_DAY, KST_DAY + 2 * 86400_000, 4))
        self.assertEqual(result["speakers"], sorted(["이서연", "하준", "코코"]))
        self.assertEqual([m["body"] for m in result["messages"]],
                         ["먼저 온 글", "늦게 도착한 앞 글", "에이전트 답", "사진을 보냈습니다."])
        self.assertEqual({m["room"] for m in result["messages"]}, {"이서연·하준"})
        self.assertEqual(result["messages"][3]["attachments"],
                         [{"kind": "image", "path": "/m/a.jpg", "text": None},
                          {"kind": "image_text", "path": "/m/a.jpg", "text": "강아지\n두 마리"}])
        self.assertEqual(result["text"], "\n".join([
            "--- 2026-11-17 ---", "[09:00] 이서연: 먼저 온 글", "[09:01] 하준: 늦게 도착한 앞 글", "[09:02] 코코: 에이전트 답",
            "--- 2026-11-18 ---", "[09:05] 하준: 사진을 보냈습니다.", "    └ [사진] 강아지 두 마리"]))
        self.assertEqual((result["truncated"], result["malformed_skipped"], result["history_complete"]), (False, 0, False))
        by_id = self.call("get_transcript", room="100", start="2026-11-17 09:01", end="2026-11-17 09:02:30")
        self.assertEqual([m["body"] for m in by_id["messages"]], ["늦게 도착한 앞 글", "에이전트 답"])
        limited = self.call("get_transcript", room="100", start=str(KST_DAY), end=str(KST_DAY + 2 * 86400_000), limit=2)
        self.assertEqual((limited["message_count"], limited["truncated"]), (2, True))

    def test_transcript_argument_errors(self):
        code = lambda **a: self.call("get_transcript", **a)["error"]
        self.assertEqual(code(room="없는방")["code"], "room_not_allowlisted")
        self.assertEqual(code(room="100", device="other")["code"], "room_not_allowlisted")
        self.assertEqual(code(room="100", start="어제"),
                         {"code": "invalid_argument", "detail": "time must be YYYY-MM-DD[ HH:MM[:SS]] (KST) or epoch ms"})
        self.assertEqual(code(room="100", start="2026-11-18", end="2026-11-17")["code"], "invalid_argument")
        self.assertEqual(code(room="100", limit=5001)["code"], "invalid_argument")
        self.assertEqual(code(room="")["code"], "invalid_argument")

    def test_transcript_defaults_to_the_last_24_hours(self):
        now = int(time.time() * 1000)
        self.notify("100", "하준", "방금", now - 60_000)
        self.notify("100", "하준", "이틀 전", now - 2 * 86400_000)
        result = self.call("get_transcript", room="100")
        self.assertEqual([m["body"] for m in result["messages"]], ["방금"])
        self.assertLess(abs(result["end_ms"] - now), 5000)
        self.assertEqual(result["end_ms"] - result["start_ms"], 86400_000)

    def test_search_is_policy_scoped_and_labels_rooms(self):
        self.notify("100", "하준", "회의 3시", KST_DAY + 10)
        self.notify("200", "모르는사람", "회의 취소", KST_DAY + 20)
        self.notify("200", "이서연", "회의록 줘", KST_DAY + 30)
        self.notify("100", "나", "회의실 예약했어요", KST_DAY + 40, self=True)
        self.notify("999", "외부인", "회의 참석", KST_DAY + 50)
        self.relay.req("/api/kakao/notify", dict(package="com.kakao.talk", key="plain", body="회의 이름방",
                                                 time=KST_DAY + 60, device="d", sender="철수", room="이름방"))
        result = self.call("search_messages", query=" 회의 ")
        self.assertEqual([(m["id"], m["room"], m["speaker"]) for m in result["messages"]],
                         [(4, "이서연·하준", "코코"), (3, "이서연", "이서연"), (1, "이서연·하준", "하준")])
        self.assertEqual((result["query"], result["count"]), ("회의", 3))
        self.assertEqual(result["text"], "\n".join([
            "[이서연·하준 2026-11-17 00:00] 코코: 회의실 예약했어요", "[이서연 2026-11-17 00:00] 이서연: 회의록 줘",
            "[이서연·하준 2026-11-17 00:00] 하준: 회의 3시"]))
        self.assertEqual([m["id"] for m in self.call("search_messages", query="회의", room="이서연")["messages"]], [3])
        self.assertEqual([m["id"] for m in self.call("search_messages", query="회의", limit=1)["messages"]], [4])
        ranged = self.call("search_messages", query="회의", start=str(KST_DAY + 10), end=str(KST_DAY + 30))
        self.assertEqual([m["id"] for m in ranged["messages"]], [1])
        code = lambda **a: self.call("search_messages", **a)["error"]["code"]
        self.assertEqual(code(query="x", room="없는방"), "room_not_allowlisted")
        self.assertEqual(code(query="  "), "invalid_argument")
        self.assertEqual(code(query="x" * 101), "invalid_argument")
        self.assertEqual(code(query="x", limit=201), "invalid_argument")
        self.assertEqual(code(query="x", start="언제"), "invalid_argument")


class Replying(Base):
    def observe(self):
        self.notify("100", "하준", "질문입니다", KST_DAY)
        self.relay.req("/api/kakao/notify", dict(package="com.kakao.talk", key="plain", body="이름방 질문",
                                                 time=KST_DAY + 1, device="d", sender="철수", room="이름방"))
        return self.call("list_messages")["messages"]

    def test_reply_needs_policy_approval_observation_and_exact_target(self):
        rows = self.observe()
        args = dict(message_id=rows[0]["id"], room=rows[0]["room"], sender="하준", text="답변", operation_id="op-1")
        code = lambda **a: self.call("reply_message", **a)["error"]["code"]
        self.assertEqual(code(**args), "explicit_user_approval_required")
        self.assertEqual(code(**dict(args, message_id=77), confirmed=True), "message_not_observed")
        self.assertEqual(code(**dict(args, room="다른방"), confirmed=True), "target_not_allowlisted_or_mismatch")
        self.assertEqual(code(**dict(args, sender="이서연"), confirmed=True), "target_not_allowlisted_or_mismatch")
        self.assertEqual(code(**dict(args, text="  "), confirmed=True), "invalid_text")
        self.assertEqual(code(**dict(args, text="가" * 2667), confirmed=True), "invalid_text")
        self.assertEqual(code(**dict(args, operation_id="bad id!"), confirmed=True), "invalid_operation_id")
        self.assertEqual(code(**dict(args, message_id=0), confirmed=True), "invalid_argument")
        self.assertEqual(self.relay.req("/api/kakao/status")[1]["pending_commands"], 0)
        self.write_policy(dict(self.POLICY, reply_enabled=False))
        self.assertEqual(code(**args, confirmed=True), "reply_disabled")

    def test_reply_is_durable_and_never_dispatched_twice(self):
        rows = self.observe()
        args = dict(message_id=rows[1]["id"], room="이름방", sender="철수", text="답변입니다", operation_id="op-2",
                    confirmed=True)
        first = self.call("reply_message", **args)
        self.assertEqual((first["ok"], first["outcome"], first["sent"], first["operation_id"]), (True, "queued", False, "op-2"))
        self.assertEqual(len(first["command_id"]), 32)
        again = self.call("reply_message", **args)
        self.assertEqual((again["command_id"], again["duplicate_suppressed"], again["outcome"]),
                         (first["command_id"], True, "queued"))
        self.assertEqual(self.call("reply_message", **dict(args, text="바뀐 글"))["error"]["code"], "operation_id_conflict")
        self.assertEqual(self.relay.req("/api/kakao/status")[1]["pending_commands"], 1)
        journal = json.loads((self.home / ".hermes/state/kakaotalk-mcp/op-2.json").read_text(encoding="utf-8"))
        self.assertEqual((journal["command_id"], journal["outcome"], journal["device"], journal["key"]),
                         (first["command_id"], "queued", "d", "plain"))
        # a fresh server process (no observed messages) still recognises the operation
        self.mcp.close()
        self.mcp = Mcp(self.env)
        self.assertTrue(self.mcp.call("reply_message", **args)["duplicate_suppressed"])
        pending = self.mcp.call("reply_result", operation_id="op-2")
        self.assertEqual((pending["delivery_status"], pending["sent"], pending["recipient_read"]), ("pending", False, None))
        self.deliver(first["command_id"])
        done = self.mcp.call("reply_result", operation_id="op-2")
        self.assertEqual((done["delivery_status"], done["sent"], done["command_id"]), ("sent", True, first["command_id"]))
        self.assertEqual(self.mcp.call("reply_result", operation_id="op-none")["error"]["code"], "operation_not_found")
        self.assertEqual(self.mcp.call("reply_result", operation_id="../x")["error"]["code"], "invalid_operation_id")

    def test_unknown_outcome_is_retried_with_the_same_operation_id(self):
        rows = self.observe()
        args = dict(message_id=rows[1]["id"], room="이름방", sender="철수", text="답변", operation_id="op-3", confirmed=True)
        self.relay.stop()
        uncertain = self.call("reply_message", **args)
        self.assertEqual((uncertain["ok"], uncertain["error"]["code"], uncertain["outcome"], uncertain["sent"]),
                         (False, "relay_unavailable", "unknown", False))
        self.assertEqual(self.call("reply_result", operation_id="op-3")["outcome"], "unknown")
        self.relay.start()
        recovered = self.call("reply_message", **args)
        self.assertEqual((recovered["ok"], recovered["outcome"]), (True, "queued"))
        self.assertTrue(self.call("reply_message", **args)["duplicate_suppressed"])
        self.assertEqual(self.relay.req("/api/kakao/status")[1]["pending_commands"], 1)

    def test_removing_the_room_from_the_policy_blocks_follow_ups(self):
        rows = self.observe()
        args = dict(message_id=rows[1]["id"], room="이름방", sender="철수", text="답변", operation_id="op-4", confirmed=True)
        self.call("reply_message", **args)
        self.write_policy(dict(self.POLICY, chats=self.POLICY["chats"][:3]))
        self.assertEqual(self.call("reply_message", **args)["error"]["code"], "target_not_allowlisted")
        self.assertEqual(self.call("reply_result", operation_id="op-4")["error"]["code"], "target_not_allowlisted")

    @rust_only
    def test_d1_reply_result_works_in_rooms_named_by_chat_id(self):
        rows = self.observe()
        args = dict(message_id=rows[0]["id"], room=rows[0]["room"], sender="하준", text="답변", operation_id="op-5",
                    confirmed=True)
        first = self.call("reply_message", **args)
        self.assertEqual(first["outcome"], "queued")
        self.assertTrue(self.call("reply_message", **args)["duplicate_suppressed"])
        self.deliver(first["command_id"])
        self.assertEqual(self.call("reply_result", operation_id="op-5")["delivery_status"], "sent")

    def test_post_to_room_needs_the_owner_and_a_recent_notification(self):
        self.notify("100", "하준", "첫 글", KST_DAY)
        self.notify("100", "이서연", "소유자 발언", KST_DAY + 1)
        self.notify("100", "하준", "최근 글", KST_DAY + 2, key="0|com.kakao.talk|2|100|9")
        self.notify("300", "박지호", "소유자 없는 방", KST_DAY + 3)
        code = lambda *a, **k: self.call("post_to_room", **dict(zip(("room", "text", "operation_id"), a)), **k)["error"]["code"]
        self.assertEqual(code("이서연·하준", "링크", "p1"), "explicit_user_approval_required")
        done = self.call("post_to_room", room="이서연·하준", text="링크", operation_id="p1", confirmed=True)
        self.assertEqual((done["ok"], done["outcome"]), (True, "queued"))
        claimed = self.relay.req("/api/kakao/commands?device=d&wait=0")[1]["commands"]
        self.assertEqual([(c["key"], c["text"]) for c in claimed], [("0|com.kakao.talk|2|100|9", "링크")])
        self.assertEqual(code("박지호", "x", "p2", confirmed=True), "owner_absent")
        self.assertEqual(code("없는방", "x", "p3", confirmed=True), "room_not_allowlisted")
        self.assertEqual(code("이름방", "x", "p4", confirmed=True), "room_has_no_chat_id")
        self.assertEqual(code("이서연", "x", "p5", confirmed=True), "owner_absent")      # nobody has spoken there yet
        self.write_policy(dict(self.POLICY, owner_names=[]))
        self.assertEqual(code("이서연", "x", "p6", confirmed=True), "no_recent_notification")


class Sharing(Base):
    def test_share_file_only_from_shareable_folders(self):
        outbox = self.home / ".hermes/state/kakao-outbox"
        (outbox / "회의록 11월.md").write_text("x", encoding="utf-8")
        (self.home / "secret.env").write_text("KEY=1")
        os.symlink(self.home / "secret.env", outbox / "link.md")
        result = self.call("share_file", path=str(outbox / "회의록 11월.md"), days=3)
        self.assertEqual((result["ok"], result["days"]), (True, 3))
        self.assertLess(abs(result["expires_at"] - (time.time() + 3 * 86400)), 10)
        prefix, token, name = result["url"].rsplit("/", 2)
        self.assertEqual((prefix, name), ("https://example.test/dl/k", "%ED%9A%8C%EC%9D%98%EB%A1%9D%2011%EC%9B%94.md"))
        self.assertEqual((self.home / "deliver/k" / token / "회의록 11월.md").read_text(encoding="utf-8"), "x")
        index = json.loads((self.home / ".hermes/state/kakao-shares.json").read_text(encoding="utf-8"))
        self.assertEqual((index[token]["name"], index[token]["expires_at"]), ("회의록 11월.md", result["expires_at"]))
        code = lambda **a: self.call("share_file", **a)["error"]["code"]
        self.assertEqual(code(path=str(self.home / "secret.env")), "not_shareable")
        self.assertEqual(code(path=str(outbox / "link.md")), "not_shareable")
        self.assertEqual(code(path=str(outbox / "none.md")), "file_not_found")
        self.assertEqual(code(path=str(outbox / "회의록 11월.md"), days=0), "invalid_argument")
        self.assertEqual(code(path=str(outbox / "회의록 11월.md"), days=91), "invalid_argument")
        self.assertEqual(self.call("share_file", path="~/.hermes/state/kakao-outbox/회의록 11월.md")["days"], 7)


if __name__ == "__main__":
    unittest.main(verbosity=1)
