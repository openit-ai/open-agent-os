"""Relay contract (docs/spec/kakao-relay.md). Black-box over HTTP; the same file runs against the
Python reference and the Rust implementation (KAKAO_IMPL=python|rust).

Tests marked rust_only cover defects fixed only in the Rust implementation (spec §6).
"""
import base64
import json
import os
import sqlite3
import stat
import tempfile
import threading
import time
import unittest
from urllib.request import quote

from relay_harness import Relay, impl

RUST = impl() == "rust"
rust_only = unittest.skipUnless(RUST, "defect fixed only in the Rust implementation (spec §6)")
ROOM = "0|com.kakao.talk|2|%s|1"
JPEG = b"\xff\xd8\xff" + b"0" * 64


class Base(unittest.TestCase):
    def setUp(self):
        self.tmp = tempfile.TemporaryDirectory()
        self.relay = Relay(self.tmp.name).start()
        self.req = self.relay.req

    def tearDown(self):
        self.relay.stop()
        self.tmp.cleanup()

    def notify(case, /, **fields):   # positional-only: tests pass the payload field named "self"
        payload = dict(package="com.kakao.talk", key="k", body="b", time=1000, device="d")
        payload.update(fields)
        return case.req("/api/kakao/notify", payload)

    def messages(self, query=""):
        return self.req("/api/kakao/messages" + query)[1]["messages"]

    def reply(self, **fields):
        payload = dict(device="d", key="k", text="t", approved=True, request_id="r1")
        payload.update(fields)
        return self.req("/api/kakao/reply", payload)

    def claim(self, device="d", wait=0):
        return self.req("/api/kakao/commands?device=%s&wait=%s" % (device, wait))[1]["commands"]

    def sql(self, statement, args=()):
        connection = sqlite3.connect(str(self.relay.db), timeout=10)
        try:
            return connection.execute(statement, args).fetchall()
        finally:
            connection.close()


class CommonRules(Base):
    def test_r01_short_paths_are_aliases(self):
        self.assertEqual(self.req("/notify", dict(package="p", key="k", body="b", time=1, device="d"))[0], 200)
        self.assertEqual(len(self.req("/messages")[1]["messages"]), 1)
        self.assertEqual(self.req("/status")[1]["message_count"], 1)

    def test_r02_every_endpoint_requires_the_key(self):
        for path, data in (("/api/kakao/status", None), ("/api/kakao/messages", None),
                           ("/api/kakao/notify", {"x": 1}), ("/api/kakao/nope", None)):
            self.assertEqual(self.req(path, data, auth=False), (401, {"error": "unauthorized"}), path)
            self.assertEqual(self.req(path, data, key="wrong")[0], 401, path)
            self.assertEqual(self.req(path, data, key=self.relay.key + "x")[0], 401, path)

    def test_r04_post_body_must_be_a_json_object(self):
        for raw in (b"[1]", b'"text"', b"{not json", b"\xff\xfe"):
            self.assertEqual(self.req("/api/kakao/notify", raw=raw), (400, {"error": "invalid request"}), raw)

    def test_r04_oversized_body_is_refused(self):
        big = json.dumps(dict(package="p", key="k", time=1, device="d", body="x", pad="y" * 2_000_001)).encode()
        self.assertEqual(self.req("/api/kakao/notify", raw=big)[0], 400)

    def test_r05_unknown_paths(self):
        self.assertEqual(self.req("/api/kakao/nope"), (404, {"error": "not found"}))
        self.assertEqual(self.req("/api/kakao/nope", {"a": 1}), (404, {"error": "not found"}))

    def test_r03_korean_is_not_escaped(self):
        self.notify(body="안녕하세요", sender="이서연")
        import urllib.request
        request = urllib.request.Request(self.relay.url + "/api/kakao/messages",
                                         headers={"Authorization": "Bearer " + self.relay.key})
        with urllib.request.urlopen(request, timeout=5) as response:
            raw = response.read()
            self.assertEqual(response.headers["Content-Type"], "application/json; charset=utf-8")
            self.assertEqual(response.headers["Cache-Control"], "no-store")
        self.assertIn("안녕하세요".encode(), raw)


class Connections(Base):
    def test_every_answer_closes_the_connection(self):
        # What the phone app has always seen from the reference server (HTTP/1.0 style).
        import http.client
        connection = http.client.HTTPConnection("127.0.0.1", self.relay.port, timeout=5)
        connection.request("GET", "/api/kakao/status", headers={"Authorization": "Bearer " + self.relay.key,
                                                                 "Connection": "Keep-Alive"})
        response = connection.getresponse()
        self.assertEqual((response.status, json.load(response)["ok"]), (200, True))
        self.assertTrue(response.will_close)
        connection.close()

    def test_small_answers_are_not_delayed(self):
        slowest = 0.0
        for index in range(30):
            started = time.time()
            if index % 2:
                self.req("/api/kakao/status")
            else:
                self.notify(body="b%d" % index, time=index)
            slowest = max(slowest, time.time() - started)
        self.assertLess(slowest, 0.03)


class Notify(Base):
    def test_dedup_and_no_inline_reply(self):
        payload = dict(key="fixture-key", body="fixture, not received", time=123456789, device="fixture-a",
                       event_id="fixture-event")
        code, first = self.notify(**payload)
        self.assertEqual(code, 200)
        _, second = self.notify(**payload)
        self.assertEqual(first["id"], second["id"])
        self.assertEqual((first["duplicate"], second["duplicate"]), (False, True))
        self.assertEqual(set(first), {"id", "event_id", "duplicate", "media"})
        rows = self.messages()
        self.assertEqual(len(rows), 1)
        self.assertEqual(rows[0]["body"], payload["body"])
        self.assertEqual(self.claim("fixture-a"), [])

    def test_r10_required_fields(self):
        good = dict(package="p", key="k", body="b", time=1, device="d")
        for field in ("package", "key", "device", "time"):
            bad = dict(good)
            del bad[field]
            self.assertEqual(self.req("/api/kakao/notify", bad)[0], 400, field)
        for patch in ({"device": "  "}, {"device": 5}, {"time": True}, {"time": "1"}, {"time": -1},
                      {"time": 2 ** 53 + 2}, {"device": "d" * 257}, {"key": "k" * 4097},
                      {"body": "x" * 65537}, {"event_id": "e" * 257}, {"event_id": 5},
                      {"sender_key": "s" * 513}):
            self.assertEqual(self.req("/api/kakao/notify", dict(good, **patch))[0], 400, patch)

    def test_r06_limits_count_characters_not_bytes(self):
        self.assertEqual(self.notify(device="가" * 256, body="나" * 65536)[0], 200)

    def test_r10_fractional_time_is_truncated(self):
        self.notify(time=1500.9)
        self.assertEqual(self.messages()[0]["time"], 1500)

    def test_r11_legacy_field_names(self):
        code, _ = self.req("/api/kakao/notify", dict(pkg="p", notif_key="k9", text="옛 이름", posted_at=77, device="d"))
        self.assertEqual(code, 200)
        row = self.messages()[0]
        self.assertEqual((row["package"], row["key"], row["body"], row["time"]), ("p", "k9", "옛 이름", 77))
        self.assertEqual((row["pkg"], row["notif_key"], row["text"], row["posted_at"]), ("p", "k9", "옛 이름", 77))

    def test_r12_body_or_image_required(self):
        self.assertEqual(self.notify(body="   "), (400, {"error": "body or image required"}))
        self.assertEqual(self.notify(body=None), (400, {"error": "body or image required"}))
        code, result = self.notify(body="", image_b64=base64.b64encode(JPEG).decode())
        self.assertEqual((code, result["media"]), (200, True))

    def test_r13_null_sender_and_room_become_empty(self):
        self.notify(sender=None, room=None)
        row = self.messages()[0]
        self.assertEqual((row["sender"], row["room"], row["sender_key"]), ("", "", None))

    def test_r14_default_event_id_is_a_fingerprint(self):
        _, first = self.notify(body="같은 글", sender="철수", room="방")
        _, again = self.notify(body="같은 글", sender="철수", room="방")
        _, other = self.notify(body="같은 글", sender="영희", room="방")
        self.assertEqual(len(first["event_id"]), 64)
        self.assertEqual(first["event_id"], again["event_id"])
        self.assertTrue(again["duplicate"])
        self.assertNotEqual(first["event_id"], other["event_id"])
        # the fingerprint is defined by the reference implementation; both must agree
        import hashlib
        expected = hashlib.sha256(json.dumps(["d", "com.kakao.talk", "k", 1000, "같은 글", "철수", "방"],
                                             ensure_ascii=False, separators=(",", ":")).encode()).hexdigest()
        self.assertEqual(first["event_id"], expected)

    def test_r15_chat_id_from_notification_key(self):
        cases = {"0|com.kakao.talk|2|447725480_484698782885662|10346": "484698782885662",
                 "0|com.kakao.talk|2|484707922009907|10346": "484707922009907",
                 "k-selftest": None, "0|other.app|2|123|1": None, "0|com.kakao.talk|2|abc|1": None,
                 "0|com.kakao.talk|2": None}
        for index, key in enumerate(cases):
            self.notify(key=key, time=index + 1, body="m%d" % index)
        got = {row["key"]: row["chat_id"] for row in self.messages()}
        self.assertEqual(got, cases)

    def test_r15_group_is_separate_from_one_to_one(self):
        self.notify(key=ROOM % "111", body="1:1", sender="서연", room="서연")
        self.notify(key=ROOM % "222", body="단톡", sender="서연", room="서연")
        self.assertEqual([r["body"] for r in self.messages("?chat_id=222")], ["단톡"])

    def test_r17_same_group_message_with_shifting_room_name_is_stored_once(self):
        base = dict(key=ROOM % "333", body="안녕", time=5000, sender="서연")
        self.notify(room="서연", event_id="m1:x1", **base)
        _, dup = self.notify(room="도윤", event_id="m1:x2", **base)
        self.assertTrue(dup["duplicate"])
        self.notify(room="도윤", event_id="m1:x3", **dict(base, body="다른 말"))
        self.assertEqual(len(self.messages("?chat_id=333")), 2)

    def test_speaker_fields_and_room_time_filter(self):
        base = dict(key="k", time=1000, room="단톡")
        self.notify(body="a", sender="철수", sender_key="u1", group=True, event_id="m1:a", **base)
        self.notify(**dict(base, body="b", sender="나", self=True, group=True, time=2000, event_id="m1:b"))
        self.notify(body="a", sender="철수", sender_key="u1", group=True, event_id="m1:a", **base)
        self.notify(**dict(base, body="c", sender="영희", room="다른방", time=1500, event_id="m1:c"))
        rows = self.messages("?room=" + quote("단톡"))
        self.assertEqual([(r["body"], r["sender_key"], r["is_self"], r["is_group"]) for r in rows],
                         [("a", "u1", 0, 1), ("b", None, 1, 1)])
        self.assertEqual([r["body"] for r in self.messages("?from=1500&to=2000")], ["c"])

    def test_r19_image_is_stored_privately_under_a_hashed_name(self):
        code, result = self.notify(event_id="../../escape", image_b64=base64.b64encode(JPEG).decode(), truncated=True)
        self.assertEqual((code, result["media"]), (200, True))
        row = self.messages()[0]
        path = row["media_path"]
        self.assertEqual(os.path.dirname(path), str(self.relay.media))
        self.assertEqual(len(os.path.basename(path)), 36)
        self.assertEqual(open(path, "rb").read(), JPEG)
        self.assertEqual(stat.S_IMODE(os.stat(path).st_mode), 0o600)
        self.assertEqual(stat.S_IMODE(os.stat(self.relay.media).st_mode), 0o700)
        self.assertEqual(row["truncated"], 1)

    def test_r19_bad_or_oversized_image_keeps_the_message(self):
        _, result = self.notify(event_id="e1", image_b64="!!!not base64!!!")
        self.assertEqual((result["media"], result["duplicate"]), (False, False))
        big = base64.b64encode(b"\xff\xd8\xff" + b"0" * 900_000).decode()
        _, result = self.notify(event_id="e2", time=2, image_b64=big)
        self.assertFalse(result["media"])
        self.assertEqual([r["media_path"] for r in self.messages()], [None, None])

    @rust_only
    def test_r19_waiting_reader_never_sees_a_photo_message_without_its_path(self):
        image = base64.b64encode(b"\xff\xd8\xff" + b"0" * 890_000).decode()
        since = 0
        for turn in range(10):
            box = {}

            def poll():
                box["rows"] = self.req("/api/kakao/messages?since=%d&wait=15" % since)[1]["messages"]

            thread = threading.Thread(target=poll)
            thread.start()
            time.sleep(0.1)
            self.notify(body="사진 %d" % turn, time=turn + 1, image_b64=image)
            thread.join(timeout=20)
            self.assertFalse(thread.is_alive())
            self.assertTrue(box["rows"][0]["media_path"], "turn %d" % turn)
            since = box["rows"][-1]["id"]

    @rust_only
    def test_d2_non_image_payload_is_not_stored(self):
        _, result = self.notify(event_id="e1", image_b64=base64.b64encode(b"#!/bin/sh\necho hi\n" * 8).decode())
        self.assertFalse(result["media"])
        _, result = self.notify(event_id="e2", time=2, image_b64=base64.b64encode(b"\x89PNG\r\n\x1a\n" + b"0" * 32).decode())
        self.assertTrue(result["media"])


class ReplyAndCommands(Base):
    def test_r40_reply_needs_explicit_approval(self):
        for approved in (False, None, "true", 1):
            self.assertEqual(self.reply(approved=approved),
                             (403, {"error": "explicit target/content approval required"}), approved)
        self.assertEqual(self.claim(), [])

    def test_r41_reply_validation(self):
        for patch in ({"text": ""}, {"text": "x" * 16385}, {"request_id": ""}, {"device": None},
                      {"ttl": 0}, {"ttl": 301}, {"ttl": "60"}, {"ttl": True}, {"key": None}):
            self.assertEqual(self.reply(**patch)[0], 400, patch)
        code, _ = self.req("/api/kakao/reply", dict(device="d", notif_key="k", text="t", approved=True, request_id="r"))
        self.assertEqual(code, 200)

    def test_r42_request_id_is_idempotent_and_conflicts_are_refused(self):
        _, first = self.reply()
        _, again = self.reply()
        self.assertEqual((again["id"], again["duplicate"], again["result"]), (first["id"], True, None))
        self.assertEqual(again["expires_at"], first["expires_at"])
        self.assertEqual(self.reply(text="다른 글"), (409, {"error": "request_id conflicts with previous content"}))
        self.assertEqual(self.reply(key="other")[0], 409)
        self.assertEqual(self.reply(device="d2")[1]["duplicate"], False)   # scoped per device
        self.assertEqual(len(self.claim()), 1)

    def test_r43_reply_shape_and_ttl(self):
        before = int(time.time() * 1000)
        _, result = self.reply(ttl=30)
        self.assertEqual(set(result), {"id", "expires_at", "duplicate"})
        self.assertEqual(len(result["id"]), 32)
        self.assertTrue(before + 30000 <= result["expires_at"] <= before + 32000)

    def test_r52_lease_prevents_double_delivery(self):
        _, command = self.reply(text="한 번만")
        first = self.claim()
        self.assertEqual([(c["id"], c["device"], c["key"], c["text"], c["attempt"]) for c in first],
                         [(command["id"], "d", "k", "한 번만", 1)])
        self.assertEqual(first[0]["expires_at"], command["expires_at"])
        self.assertEqual(self.claim(), [])
        self.assertEqual(self.claim("other-device"), [])

    def test_r52_at_most_twenty_in_id_order(self):
        ids = [self.reply(request_id="r%d" % i)[1]["id"] for i in range(23)]
        self.assertEqual([c["id"] for c in self.claim()], ids[:20])
        self.assertEqual([c["id"] for c in self.claim()], ids[20:])

    def test_r53_server_time_and_wait_bounds(self):
        started = time.time()
        code, result = self.req("/api/kakao/commands?device=d&wait=0")
        self.assertEqual(code, 200)
        self.assertLess(abs(result["server_time"] - started * 1000), 3000)
        self.assertEqual(self.req("/api/kakao/commands?wait=0")[0], 400)
        self.assertEqual(self.req("/api/kakao/commands?device=d&wait=abc")[0], 400)
        self.assertEqual(self.req("/api/kakao/commands?device=d&wait=nan")[0], 400)
        self.assertEqual(self.req("/api/kakao/commands?device=d&wait=-5")[0], 200)

    def test_r50_long_poll_wakes_on_reply(self):
        box = {}

        def poll():
            started = time.time()
            box["commands"] = self.claim(wait=15)
            box["elapsed"] = time.time() - started

        thread = threading.Thread(target=poll)
        thread.start()
        time.sleep(0.5)
        _, command = self.reply(text="깨우기")
        thread.join(timeout=10)
        self.assertFalse(thread.is_alive())
        self.assertEqual([c["id"] for c in box["commands"]], [command["id"]])
        self.assertLess(box["elapsed"], 2.0)

    def test_r50_long_poll_returns_empty_after_wait(self):
        started = time.time()
        self.assertEqual(self.claim(wait=1), [])
        self.assertTrue(0.9 <= time.time() - started < 3.0)

    def test_r51_expired_commands_are_never_delivered(self):
        _, command = self.reply(ttl=1)
        time.sleep(1.2)
        self.assertEqual(self.claim(), [])
        status = self.req("/api/kakao/command?id=" + command["id"])[1]["command"]
        self.assertEqual((status["status"], status["result"], status["acked"]), ("failed", "expired", True))

    @rust_only
    def test_d1_expiry_is_visible_without_a_phone_poll(self):
        _, command = self.reply(ttl=1)
        time.sleep(1.2)
        status = self.req("/api/kakao/command?id=" + command["id"])[1]["command"]
        self.assertEqual((status["status"], status["result"], status["acked"]), ("failed", "expired", True))

    def test_r60_ack_validation(self):
        _, command = self.reply()
        self.claim()
        self.assertEqual(self.req("/api/kakao/ack", dict(device="d", command_id=command["id"], result="bogus"))[0], 400)
        self.assertEqual(self.req("/api/kakao/ack", dict(device="d", command_id="nope", result="failed")),
                         (404, {"error": "command not found for device"}))
        self.assertEqual(self.req("/api/kakao/ack", dict(device="x", command_id=command["id"], result="failed"))[0], 404)

    def test_r62_first_terminal_result_wins(self):
        _, command = self.reply()
        self.claim()
        ack = lambda result: self.req("/api/kakao/ack", dict(device="d", command_id=command["id"], result=result))[1]
        self.assertEqual(ack("failed"), {"ok": True, "terminal": True, "result": "failed"})
        self.assertEqual(ack("intent_sent"), {"ok": True, "terminal": True, "result": "failed"})
        self.assertEqual(self.req("/api/kakao/command?id=" + command["id"])[1]["command"]["status"], "failed")
        self.assertEqual(self.messages(), [])

    def test_r63_non_terminal_ack_schedules_a_retry(self):
        _, command = self.reply()
        self.claim()
        now = int(time.time() * 1000)
        _, result = self.req("/api/kakao/ack", dict(device="d", command_id=command["id"], result="cache_unavailable"))
        self.assertEqual(result, {"ok": True, "terminal": False, "result": "cache_unavailable"})
        status = self.req("/api/kakao/command?id=" + command["id"])[1]["command"]
        self.assertEqual((status["status"], status["result"], status["acked"], status["attempts"]),
                         ("pending", "cache_unavailable", False, 1))
        lease = self.sql("SELECT lease_until FROM commands WHERE command_id=?", (command["id"],))[0][0]
        self.assertTrue(now + 14000 <= lease <= now + 17000)
        self.assertEqual(self.claim(), [])        # not redelivered before the retry interval
        # a later terminal ack still closes it
        _, result = self.req("/api/kakao/ack", dict(device="d", command_id=command["id"], result="intent_sent"))
        self.assertEqual(result["terminal"], True)

    def test_r64_acked_reply_becomes_self_message_once(self):
        self.notify(key="k1", body="질문", sender="철수", room="방", event_id="m1:q")
        _, command = self.reply(key="k1", text="답변", request_id="r")
        self.claim()
        for _ in range(2):
            self.req("/api/kakao/ack", dict(device="d", command_id=command["id"], result="intent_sent"))
        rows = self.messages()
        self.assertEqual([(r["sender"], r["room"], r["body"], r["is_self"]) for r in rows],
                         [("철수", "방", "질문", 0), ("나", "방", "답변", 1)])
        self.assertEqual(rows[1]["event_id"], "cmd:" + command["id"])
        when = rows[1]["posted_at"]
        _, again = self.notify(key="k1", body="답변", time=when + 5000, sender="나", room="방", self=True, event_id="m1:self")
        self.assertTrue(again["duplicate"])
        self.assertEqual(len(self.messages()), 2)
        # outside the matching window it is a different message
        _, later = self.notify(key="k1", body="답변", time=when + 181000, sender="나", room="방", self=True, event_id="m1:self2")
        self.assertFalse(later["duplicate"])

    def test_r64_reply_without_a_known_room_is_not_recorded(self):
        _, command = self.reply(key="never-seen")
        self.claim()
        self.req("/api/kakao/ack", dict(device="d", command_id=command["id"], result="intent_sent"))
        self.assertEqual(self.messages(), [])
        self.assertEqual(self.req("/api/kakao/command?id=" + command["id"])[1]["command"]["status"], "sent")

    def test_r71_unknown_status(self):
        _, command = self.reply()
        self.assertEqual(self.req("/api/kakao/command?id=" + command["id"])[1]["command"]["status"], "pending")
        self.claim()
        self.req("/api/kakao/ack", dict(device="d", command_id=command["id"], result="intent_unknown"))
        self.assertEqual(self.req("/api/kakao/command?id=" + command["id"])[1]["command"],
                         {"id": command["id"], "device": "d", "key": "k", "text": "t", "status": "unknown",
                          "result": "intent_unknown", "acked": True, "attempts": 1})
        self.assertEqual(self.req("/api/kakao/command?id=missing"), (404, {"error": "not found"}))
        self.assertEqual(self.req("/api/kakao/command"), (404, {"error": "not found"}))


class ReadSide(Base):
    def test_r30_since_limit_and_order(self):
        for index in range(5):
            self.notify(body="m%d" % index, time=index + 1)
        self.assertEqual([r["body"] for r in self.messages("?since=2&limit=2")], ["m2", "m3"])
        self.assertEqual(len(self.messages("?limit=0")), 1)
        self.assertEqual(len(self.messages("?limit=-3")), 1)
        self.assertEqual(len(self.messages("?since=-9")), 5)
        for bad in ("?since=x", "?limit=x", "?from=x", "?to=1.5"):
            self.assertEqual(self.req("/api/kakao/messages" + bad)[0], 400, bad)

    def test_r30_limit_is_capped_at_200(self):
        connection = sqlite3.connect(str(self.relay.db))
        connection.executemany("INSERT INTO messages(pkg,sender,room,text,posted_at,notif_key,received_at,device,event_id) "
                               "VALUES('p','s','r','t',?,'k',0,'d',?)", [(i, "e%d" % i) for i in range(205)])
        connection.commit()
        connection.close()
        self.assertEqual(len(self.messages("?limit=999")), 200)

    def test_r32_row_shape(self):
        self.notify(key=ROOM % "42", sender="하준", room="방", sender_key="u9", group=True)
        row = self.messages()[0]
        self.assertEqual(set(row), {"id", "pkg", "sender", "room", "text", "posted_at", "notif_key", "received_at",
                                    "device", "event_id", "media_path", "truncated", "sender_key", "is_self",
                                    "is_group", "chat_id", "package", "key", "body", "time", "annotations"})
        self.assertEqual((row["chat_id"], row["is_group"], row["is_self"], row["truncated"], row["annotations"]),
                         ("42", 1, 0, 0, []))
        self.assertLess(abs(row["received_at"] - time.time()), 5)

    def test_r80_chat_lists_speakers_and_latest(self):
        base = dict(key=ROOM % "444", room="x")
        self.notify(body="a", sender="하준", time=1, event_id="m1:1", **base)
        self.notify(body="b", sender="이서연", time=2, event_id="m1:2", **base)
        self.notify(body="c", sender="나", self=True, time=3, event_id="m1:3", **base)
        self.notify(body="d", sender="하준", time=4, event_id="m1:4", device="other", **base)
        _, chat = self.req("/api/kakao/chat?chat_id=444&device=d")
        self.assertEqual((chat["chat_id"], chat["speakers"], chat["latest"]["text"]), ("444", ["하준", "이서연"], "b"))
        self.assertEqual(chat["latest"]["notif_key"], ROOM % "444")
        self.assertEqual(self.req("/api/kakao/chat?chat_id=444")[1]["latest"]["text"], "d")
        self.assertEqual(self.req("/api/kakao/chat?chat_id=999")[1], {"chat_id": "999", "speakers": [], "latest": None})
        self.assertEqual(self.req("/api/kakao/chat")[0], 400)

    def test_r91_search_korean_substrings_and_short_terms(self):
        base = dict(key=ROOM % "555", room="x")
        self.notify(body="내일 회의는 3시에 합니다", sender="이서연", time=1, event_id="m1:1", **base)
        self.notify(body="점심 메뉴 정해요", sender="하준", time=2, event_id="m1:2", **base)
        self.notify(key=ROOM % "666", body="다른 방 회의록", sender="철수", time=3, event_id="m1:3", room="x")
        hits = lambda path: [m["text"] for m in self.req(path)[1]["messages"]]
        self.assertEqual(hits("/search?q=" + quote("회의는")), ["내일 회의는 3시에 합니다"])
        self.assertEqual(hits("/search?q=" + quote("회의") + "&chat_id=555"), ["내일 회의는 3시에 합니다"])
        self.assertEqual(hits("/search?q=" + quote("회의")), ["다른 방 회의록", "내일 회의는 3시에 합니다"])
        self.assertEqual(hits("/search?q=" + quote("하준")), ["점심 메뉴 정해요"])
        self.assertEqual(hits("/search?q=" + quote("100%")), [])
        self.assertEqual(hits("/search?q=" + quote("회의") + "&limit=1"), ["다른 방 회의록"])
        self.assertEqual(hits("/search?q=" + quote("회의") + "&from=1&to=3"), ["내일 회의는 3시에 합니다"])
        code, body = self.req("/search?q=" + quote('"3시" OR x'))
        self.assertEqual((code, body["messages"]), (200, []))
        for bad in ("/search", "/search?q=", "/search?q=" + quote("   "), "/search?q=" + "x" * 101,
                    "/search?q=a&limit=x"):
            self.assertEqual(self.req(bad)[0], 400, bad)

    def test_r100_annotations_attach_to_messages(self):
        _, m = self.notify(key=ROOM % "777", room="x", body="사진을 보냈습니다.", sender="하준", event_id="m1:p")
        ok = lambda body: self.req("/api/kakao/annotate", body)[0]
        self.assertEqual(ok(dict(message_id=m["id"], kind="image", path="/m/a.jpg")), 200)
        self.assertEqual(ok(dict(message_id=m["id"], kind="image_text", path="/m/a.jpg", text="강아지 사진")), 200)
        self.assertEqual(ok(dict(message_id=m["id"], kind="image_text", path="/m/a.jpg", text="강아지 두 마리")), 200)
        self.assertEqual(ok(dict(message_id=m["id"], kind="bogus")), 400)
        self.assertEqual(ok(dict(message_id=str(m["id"]), kind="image")), 400)
        self.assertEqual(ok(dict(message_id=True, kind="image")), 400)
        self.assertEqual(ok(dict(message_id=m["id"], kind="image", path=5)), 400)
        self.assertEqual(ok(dict(message_id=m["id"], kind="image_text", text="x" * 20001)), 400)
        self.assertEqual(self.req("/api/kakao/annotate", dict(message_id=99999, kind="image")),
                         (404, {"error": "message not found"}))
        row = self.messages("?chat_id=777")[0]
        self.assertEqual(row["annotations"], [{"kind": "image", "path": "/m/a.jpg", "text": None},
                                              {"kind": "image_text", "path": "/m/a.jpg", "text": "강아지 두 마리"}])
        found = self.req("/search?q=" + quote("강아지") + "&chat_id=777")[1]["messages"]
        self.assertEqual([(x["id"], len(x["annotations"])) for x in found], [(m["id"], 2)])

    def test_r110_cache_status_and_status(self):
        self.assertEqual(self.req("/api/kakao/cache-status", dict(device="d", restored=3, at=1)), (200, {"ok": True}))
        for bad in (dict(device="d", restored=-1), dict(device="d", restored="3"), dict(device="d", restored=True),
                    dict(restored=1)):
            self.assertEqual(self.req("/api/kakao/cache-status", bad)[0], 400, bad)
        value = json.loads(self.sql("SELECT value FROM meta WHERE key='cache_status:d'")[0][0])
        self.assertEqual(value["restored"], 3)
        self.assertLess(abs(value["at"] - time.time()), 5)
        self.notify()
        self.reply()
        self.assertEqual(self.req("/api/kakao/status")[1],
                         {"ok": True, "status": "up", "message_count": 1, "pending_commands": 1})


class LongPollExtensions(Base):
    """R-34, R-72: optional `wait` on /messages and /command. The Python reference ignores the
    parameter and answers at once, so callers must cope with an immediate empty answer."""

    def test_wait_is_harmless_without_news(self):
        self.assertEqual(self.req("/api/kakao/messages?since=0&wait=0"), (200, {"messages": []}))
        _, command = self.reply()
        self.assertEqual(self.req("/api/kakao/command?id=%s&wait=0" % command["id"])[1]["command"]["status"], "pending")

    @rust_only
    def test_r34_messages_wait_wakes_on_a_new_message(self):
        self.notify(body="이전 글")
        box = {}

        def poll():
            started = time.time()
            box["rows"] = self.req("/api/kakao/messages?since=1&wait=15")[1]["messages"]
            box["elapsed"] = time.time() - started

        thread = threading.Thread(target=poll)
        thread.start()
        time.sleep(0.4)
        self.notify(body="새 글", time=2000)
        thread.join(timeout=10)
        self.assertEqual([r["body"] for r in box["rows"]], ["새 글"])
        self.assertTrue(0.3 < box["elapsed"] < 1.5, box["elapsed"])
        started = time.time()
        self.assertEqual(self.req("/api/kakao/messages?since=2&wait=1")[1]["messages"], [])
        self.assertTrue(0.9 <= time.time() - started < 3.0)
        self.assertEqual(self.req("/api/kakao/messages?wait=x")[0], 400)

    @rust_only
    def test_r72_command_wait_returns_when_the_phone_answers(self):
        _, command = self.reply()
        self.claim()
        box = {}

        def poll():
            started = time.time()
            box["command"] = self.req("/api/kakao/command?id=%s&wait=15" % command["id"])[1]["command"]
            box["elapsed"] = time.time() - started

        thread = threading.Thread(target=poll)
        thread.start()
        time.sleep(0.4)
        self.req("/api/kakao/ack", dict(device="d", command_id=command["id"], result="intent_sent"))
        thread.join(timeout=10)
        self.assertEqual(box["command"]["status"], "sent")
        self.assertTrue(0.3 < box["elapsed"] < 1.5, box["elapsed"])
        self.assertEqual(self.req("/api/kakao/command?id=missing&wait=5"), (404, {"error": "not found"}))

    @rust_only
    def test_r72_command_wait_ends_at_expiry(self):
        _, command = self.reply(ttl=1)
        started = time.time()
        status = self.req("/api/kakao/command?id=%s&wait=10" % command["id"])[1]["command"]
        self.assertEqual(status["result"], "expired")
        self.assertLess(time.time() - started, 3.5)


class Storage(Base):
    def test_r120_schema(self):
        names = {row[0] for row in self.sql("SELECT name FROM sqlite_master")}
        for name in ("messages", "commands", "meta", "annotations", "messages_fts", "messages_fts_ai",
                     "messages_fts_ad", "messages_fts_au", "message_event", "command_uid", "command_request",
                     "command_pending", "message_room_time", "message_chat_time"):
            self.assertIn(name, names)
        self.assertEqual(self.sql("PRAGMA journal_mode")[0][0], "wal")
        meta = {row[0] for row in self.sql("SELECT key FROM meta")}
        self.assertTrue({"fts_v1", "backfill_replies_v1"} <= meta)

    def test_r122_old_database_is_upgraded_in_place(self):
        self.relay.stop()
        os.remove(self.relay.db)
        for suffix in ("-wal", "-shm"):
            if os.path.exists(str(self.relay.db) + suffix):
                os.remove(str(self.relay.db) + suffix)
        old = sqlite3.connect(str(self.relay.db))
        old.execute("CREATE TABLE messages(id INTEGER PRIMARY KEY AUTOINCREMENT, pkg TEXT, sender TEXT, room TEXT, "
                    "text TEXT, posted_at INTEGER, notif_key TEXT, received_at INTEGER)")
        old.execute("CREATE TABLE commands(id INTEGER PRIMARY KEY AUTOINCREMENT, notif_key TEXT, text TEXT, "
                    "created_at INTEGER, acked INTEGER DEFAULT 0)")
        old.execute("INSERT INTO messages(pkg,sender,room,text,posted_at,notif_key,received_at) "
                    "VALUES('com.kakao.talk','서연','서연','예전 메시지 검색어',5,?,6)", (ROOM % "808",))
        old.execute("INSERT INTO commands(notif_key,text,created_at) VALUES('k','unscoped',1)")
        old.commit()
        old.close()
        self.relay.start()
        row = self.messages()[0]
        self.assertEqual((row["chat_id"], row["body"], row["is_self"], row["device"]), ("808", "예전 메시지 검색어", 0, None))
        self.assertEqual([m["id"] for m in self.req("/search?q=" + quote("검색어"))[1]["messages"]], [row["id"]])
        self.assertEqual(self.claim(), [])      # R-54: old unscoped commands are never delivered

    def test_r122_past_sent_replies_are_backfilled_once(self):
        self.notify(key="k1", body="질문", sender="철수", room="방")
        _, command = self.reply(key="k1", text="답변")
        self.claim()
        self.req("/api/kakao/ack", dict(device="d", command_id=command["id"], result="intent_sent"))
        self.relay.stop()
        connection = sqlite3.connect(str(self.relay.db))
        connection.execute("DELETE FROM messages WHERE is_self=1")
        connection.execute("DELETE FROM meta WHERE key='backfill_replies_v1'")
        connection.commit()
        connection.close()
        self.relay.start()
        self.assertEqual([(r["body"], r["is_self"]) for r in self.messages()], [("질문", 0), ("답변", 1)])


if __name__ == "__main__":
    unittest.main(verbosity=1)
