"""Bridge contract (docs/spec/kakao-bridge.md). The bridge runs as a real process against an isolated
relay, a fake `hermes`, a fake `adb` and a fake phone (this test claims and acks reply commands).
The same file can also run against the original Python implementation and `oaos-kakao bridge` (KAKAO_IMPL=python|rust).

"""
import json
import os
import stat
import subprocess
import sys
import tempfile
import time
import unittest
from pathlib import Path

from relay_harness import Relay, impl, rust_bin

RUST = impl() == "rust"
rust_only = unittest.skipUnless(RUST, "defect fixed only in the Rust implementation (spec §6)")
KEY = "0|com.kakao.talk|2|%s|%s"
INTRO = ("카카오톡으로 온 메시지입니다. 평소 대화하던 것과 같은 코코로서 답하세요. "
         "답장은 카카오톡 말풍선으로 그대로 전송되므로 인사·서식·이모지 없이 3문장 이내로 짧게 쓰세요. "
         "확인하지 않은 사실은 단정하지 마세요. "
         "최근 대화를 함께 보며 전체 문맥으로 판단하고, 답이 필요한 내용만 답하세요.\n\n")
GROUP = ("[단톡방] %s — 여러 사람이 있는 방이다. 화자를 구분해 전체 흐름을 이해하세요. "
         "코코를 부르거나 멘션하면 반드시 답하고, 그 밖에는 코코가 답해야 할 내용일 때만 답하세요. "
         "%s답할 필요가 없으면 다른 말 없이 PASS 만 출력하세요.\n")

FAKE_HERMES = r'''#!/usr/bin/env python3
"""Fake `hermes chat`: records its arguments and prints what the control file says."""
import json, os, sys, time
home = os.environ["FAKE_DIR"]
with open(os.path.join(home, "calls.jsonl"), "a", encoding="utf-8") as log:
    log.write(json.dumps(sys.argv[1:], ensure_ascii=False) + "\n")
count = sum(1 for _ in open(os.path.join(home, "calls.jsonl"), encoding="utf-8"))
control = {}
try:
    control = json.load(open(os.path.join(home, "control.json"), encoding="utf-8"))
except (OSError, ValueError):
    pass
step = (control.get("steps") or [{}])[min(count, len(control.get("steps") or [{}])) - 1]
time.sleep(step.get("delay", 0))
if "raw" in step:
    sys.stdout.write(step["raw"])
else:
    print("⚠️ switching to fallback provider")
    print(json.dumps({"type": "text", "text": "중간 출력은 보내지 않는다"}, ensure_ascii=False))
    result = {"type": "result", "text": step.get("text", "답변 %d" % count), "exit_code": step.get("exit_code", 0)}
    if step.get("session", "sess-1"):
        result["session_id"] = step.get("session", "sess-1")
    print(json.dumps(result, ensure_ascii=False))
sys.stderr.write(step.get("stderr", "↻ Resumed session\n"))
sys.exit(step.get("exit", 0))
'''

FAKE_ADB = r'''#!/usr/bin/env python3
"""Fake `adb`: `shell find` prints the listing file, `pull` copies the named fixture."""
import json, os, shutil, sys
home = os.environ["FAKE_DIR"]
args = sys.argv[1:]
with open(os.path.join(home, "adb.jsonl"), "a", encoding="utf-8") as log:
    log.write(json.dumps(args, ensure_ascii=False) + "\n")
if args[:2] == ["-s", "TESTSERIAL"]:
    args = args[2:]
if args[:1] == ["shell"]:
    try:
        sys.stdout.write(open(os.path.join(home, "listing.txt"), encoding="utf-8").read())
    except OSError:
        pass
elif args[:1] == ["pull"]:
    source = os.path.join(home, "phone", os.path.basename(args[1]))
    if not os.path.exists(source):
        sys.exit(1)
    shutil.copyfile(source, args[2])
'''


class Base(unittest.TestCase):
    POLICY = {"version": 1, "reply_enabled": True, "chats": [
        {"device": "d", "room": "이서연", "chat_id": "100", "senders": ["이서연"]},
        {"device": "d", "room": "이서연·하준", "chat_id": "200", "allow_all_senders": True}]}
    HERMES = None

    def setUp(self):
        self.tmp = tempfile.TemporaryDirectory()
        self.home = Path(self.tmp.name)
        self.relay = Relay(self.tmp.name, "rust").start()
        self.state_dir = self.home / ".hermes" / "state"
        self.state_dir.mkdir(parents=True)
        (self.home / ".hermes" / "SOUL.md").write_text("당신의 이름은 '코코'입니다.\n", encoding="utf-8")
        self.fake = self.home / "fake"
        (self.fake / "phone").mkdir(parents=True)
        (self.fake / "calls.jsonl").write_text("")
        for path, source in ((self.home / ".local" / "bin" / "hermes", FAKE_HERMES), (self.home / "bin" / "adb", FAKE_ADB)):
            path.parent.mkdir(parents=True, exist_ok=True)
            path.write_text(source)
            path.chmod(0o755)
        self.policy_path = self.state_dir / "kakaotalk-policy.json"
        self.state_path = self.state_dir / "kakaotalk-bridge.json"
        self.write_policy(self.POLICY)
        if self.HERMES is not None:
            self.control(*self.HERMES)
        self.clock = int(time.time() * 1000) - 5000
        self.proc = None
        self.start_bridge()

    def start_bridge(self):
        env = {"PATH": "%s:%s" % (self.home / "bin", os.environ["PATH"]), "HOME": str(self.home),
               "KAKAO_RELAY_KEY": self.relay.key, "KAKAO_RELAY_URL": self.relay.url,
               "KAKAOTALK_POLICY": str(self.policy_path), "KAKAOTALK_BRIDGE_STATE": str(self.state_path),
               "KAKAO_DEVICE_SERIAL": "TESTSERIAL", "FAKE_DIR": str(self.fake), "PYTHONUNBUFFERED": "1",
               "KAKAO_RELAY_MEDIA_DIR": str(self.state_dir / "kakao-media")}
        if getattr(self, "OWNER_TITLE", None):
            env["KAKAO_OWNER_TITLE"] = self.OWNER_TITLE
        if impl() == "python":
            command = [sys.executable, os.environ["KAKAO_BRIDGE_PY"]]
        else:
            command = [rust_bin(), "bridge"]
        self.log_path = self.home / "bridge.log"
        self.log = open(self.log_path, "ab")
        self.proc = subprocess.Popen(command, env=env, stdout=self.log, stderr=subprocess.STDOUT, cwd=str(self.home))

    def stop_bridge(self):
        if self.proc is not None:
            self.proc.terminate()
            try:
                self.proc.wait(timeout=5)
            except subprocess.TimeoutExpired:
                self.proc.kill()
                self.proc.wait()
            self.log.close()
            self.proc = None

    def tearDown(self):
        self.stop_bridge()
        self.relay.stop()
        self.tmp.cleanup()

    # ---- fixtures -------------------------------------------------------------------------------
    def write_policy(self, policy):
        self.policy_path.write_text(json.dumps(policy, ensure_ascii=False), encoding="utf-8")

    def policy(self):
        return json.loads(self.policy_path.read_text(encoding="utf-8"))

    def control(self, *steps):
        (self.fake / "control.json").write_text(json.dumps({"steps": list(steps)}, ensure_ascii=False), encoding="utf-8")

    def notify(case, chat, sender, body, tag="1", **extra):
        case.clock += 10
        payload = dict(package="com.kakao.talk", key=KEY % (chat, tag), body=body, time=case.clock, device="d",
                       sender=sender, room=sender)
        payload.update(extra)
        code, result = case.relay.req("/api/kakao/notify", payload)
        assert code == 200, result
        return result["id"]

    def calls(self):
        return [json.loads(line) for line in (self.fake / "calls.jsonl").read_text(encoding="utf-8").splitlines()]

    def prompts(self):
        return [call[2] for call in self.calls()]

    def state(self):
        try:
            return json.loads(self.state_path.read_text(encoding="utf-8"))
        except (OSError, ValueError):       # not written yet, or caught mid-rename
            return {}

    def bridge_log(self):
        return self.log_path.read_text(encoding="utf-8", errors="replace")

    def wait_for(self, probe, timeout=12.0, what="condition"):
        deadline = time.time() + timeout
        while time.time() < deadline:
            value = probe()
            if value:
                return value
            time.sleep(0.05)
        self.fail("timed out waiting for %s\n--- bridge log ---\n%s" % (what, self.bridge_log()[-1500:]))

    def phone(self, result="intent_sent", count=1, timeout=12.0):
        """The fake phone: takes `count` reply commands and acknowledges each with `result`."""
        taken, deadline = [], time.time() + timeout
        while len(taken) < count and time.time() < deadline:
            for command in self.relay.req("/api/kakao/commands?device=d&wait=1")[1]["commands"]:
                self.relay.req("/api/kakao/ack", dict(device="d", command_id=command["id"], result=result))
                taken.append(command)
        if len(taken) < count:
            self.fail("phone got %d of %d commands\n--- bridge log ---\n%s" % (len(taken), count, self.bridge_log()[-1500:]))
        return taken

    def quiet(self, seconds=2.5):
        """Lets the bridge process what is there, then asserts nothing was asked or sent."""
        self.wait_for(lambda: self.state().get("cursor", -1) >= self.last_id(), what="cursor")
        time.sleep(seconds if impl() == "python" else 0.6)

    def last_id(self):
        rows = self.relay.req("/api/kakao/messages?since=0&limit=200")[1]["messages"]
        return rows[-1]["id"] if rows else 0

    def pending_commands(self):
        return self.relay.req("/api/kakao/status")[1]["pending_commands"]


class Answering(Base):
    def test_message_is_answered_in_the_same_room(self):
        first = self.notify("100", "이서연", "안녕하세요")
        (command,) = self.phone()
        self.assertEqual((command["key"], command["text"], command["device"]), (KEY % ("100", "1"), "답변 1", "d"))
        self.assertEqual(self.calls(), [["chat", "-q", INTRO + "[보낸사람] 이서연\n[메시지] 안녕하세요", "-Q",
                                         "--pass-session-id", "--format", "stream-json"]])
        state = self.wait_for(lambda: self.state().get("seen") and self.state(), what="state")
        self.assertEqual((state["cursor"] >= first, state["seen"], state["sessions"], state["session_id"]),
                         (True, [first], {"d|chat:100": "sess-1"}, "sess-1"))
        self.assertEqual(state["history"]["d|chat:100"][0],
                         {"id": first, "sender": "이서연", "self": False, "room": "이서연", "body": "안녕하세요", "time": self.clock})
        self.assertEqual(stat.S_IMODE(self.state_path.stat().st_mode), 0o600)
        command_state = self.relay.req("/api/kakao/command?id=" + command["id"])[1]["command"]
        self.assertEqual(command_state["status"], "sent")
        log = self.bridge_log()
        self.assertIn("ask hermes for [%d] images=0" % first, log)
        self.assertIn("result=intent_sent", log)
        self.assertNotIn("안녕하세요", log)       # message text never reaches the log
        self.assertNotIn("답변 1", log)

    def test_room_session_is_resumed_and_context_is_included(self):
        self.notify("100", "이서연", "첫 질문")
        self.phone()
        self.wait_for(lambda: self.state().get("seen"), what="first turn")
        time.sleep(0.3)
        self.notify("100", "이서연", "둘째 질문", tag="2")
        (command,) = self.phone()
        self.assertEqual(command["key"], KEY % ("100", "2"))
        second = self.calls()[1]
        self.assertEqual(second[7:], ["--resume", "sess-1"])
        self.assertEqual(second[2], INTRO + "[최근 대화]\n[이서연] 첫 질문\n[코코] 답변 1\n\n[보낸사람] 이서연\n[메시지] 둘째 질문")

    def test_rooms_have_separate_sessions(self):
        self.control({"session": "sess-a"}, {"session": "sess-b"})
        self.notify("100", "이서연", "1:1 질문")
        self.phone()
        self.wait_for(lambda: self.state().get("seen"), what="first turn")
        self.notify("200", "하준", "단톡 질문")
        self.phone()
        self.wait_for(lambda: len(self.state().get("seen", [])) == 2, what="second turn")
        self.assertEqual(self.state()["sessions"], {"d|chat:100": "sess-a", "d|chat:200": "sess-b"})
        self.assertNotIn("--resume", self.calls()[1])
        self.assertNotIn("1:1 질문", self.prompts()[1])

    OWNER_TITLE = "대표님"

    def test_group_prompt_and_pass_means_no_reply(self):
        self.control({"text": " pass. "})
        self.notify("200", "하준", "점심 뭐 먹지")
        self.wait_for(lambda: self.calls(), what="hermes call")
        prompt = self.prompts()[0]
        self.assertTrue(prompt.startswith(INTRO + "[단톡방] "))
        self.assertTrue(prompt.endswith("PASS 만 출력하세요.\n[보낸사람] 하준\n[메시지] 점심 뭐 먹지"))
        self.assertIn(GROUP % ("이서연·하준", "단톡방에서는 '대표님'라고 부르지 마세요. "), prompt)
        self.quiet()
        self.assertEqual(self.pending_commands(), 0)
        self.assertIn("no reply needed", self.bridge_log())

    def test_burst_in_one_room_is_answered_once(self):
        self.notify("200", "하준", "첫 줄")
        self.notify("200", "이서연", "둘째 줄", tag="2")
        (command,) = self.phone()
        self.assertEqual(command["key"], KEY % ("200", "2"))
        self.assertEqual(len(self.calls()), 1)
        self.assertTrue(self.prompts()[0].endswith("[보낸사람] 이서연\n[메시지] [하준] 첫 줄\n[이서연] 둘째 줄"))
        self.quiet()
        self.assertEqual(len(self.calls()), 1)

    def test_long_reply_is_cut(self):
        self.control({"text": "가" * 899 + " 나다라"})
        self.notify("100", "이서연", "길게")
        (command,) = self.phone()
        self.assertEqual(command["text"], "가" * 899 + "…")

    def test_reply_goes_to_the_newest_notification_of_the_room(self):
        self.control({"delay": 1.5}, {"text": "합친 답변"})
        self.notify("100", "이서연", "첫 질문")
        self.wait_for(lambda: self.calls(), what="hermes call")
        self.notify("100", "이서연", "추가 질문", tag="2")
        (command,) = self.phone()
        self.assertEqual((command["key"], command["text"]), (KEY % ("100", "2"), "합친 답변"))
        calls = self.calls()
        self.assertEqual(len(calls), 2)
        self.assertTrue(calls[1][2].endswith("[보낸사람] 이서연\n[메시지] 첫 질문\n[이서연] 추가 질문"))
        self.assertEqual(calls[1][7:], ["--resume", "sess-1"])
        self.quiet()
        self.assertEqual(len(self.calls()), 2)          # the folded message is not answered again
        self.assertEqual(self.pending_commands(), 0)

    @rust_only
    def test_d3_a_merged_pass_is_not_sent(self):
        self.control({"delay": 1.5}, {"text": "PASS"})
        self.notify("200", "하준", "첫 질문")
        self.wait_for(lambda: self.calls(), what="hermes call")
        self.notify("200", "하준", "아니다 됐어", tag="2")
        self.wait_for(lambda: len(self.calls()) == 2, what="re-ask")
        self.quiet()
        self.assertEqual(self.pending_commands(), 0)
        self.assertEqual(self.relay.req("/api/kakao/messages?since=0")[1]["messages"][-1]["is_self"], 0)

    @rust_only
    def test_d2_group_reply_key_follows_the_room_not_the_room_name(self):
        # A group notification carries the last speaker's name as the room name.
        self.control({"delay": 1.5}, {"text": "합친 답변"})
        self.notify("200", "하준", "첫 질문", room="하준")
        self.wait_for(lambda: self.calls(), what="hermes call")
        self.notify("200", "이서연", "다른 사람의 추가 글", tag="2", room="이서연")
        (command,) = self.phone()
        self.assertEqual(command["key"], KEY % ("200", "2"))
        self.assertEqual(len(self.calls()), 2)


class NotAnswering(Base):
    def test_unlisted_rooms_and_senders_are_ignored(self):
        self.notify("999", "외부인", "등록 안 된 방")
        self.notify("100", "모르는사람", "허용 안 된 화자")
        self.quiet()
        self.assertEqual((self.calls(), self.pending_commands()), ([], 0))
        self.assertEqual(self.state()["history"], {})
        self.assertIn("skip not-allowed", self.bridge_log())

    def test_old_and_own_messages_are_recorded_but_not_answered(self):
        self.notify("100", "이서연", "오래된 글", time=int(time.time() * 1000) - 301_000)
        own = self.notify("100", "나", "내 답장", tag="2", self=True)
        prefixed = self.notify("100", "이서연", "[코코] 흉내", tag="3")
        self.quiet()
        self.assertEqual((self.calls(), self.pending_commands()), ([], 0))
        history = self.state()["history"]["d|chat:100"]
        self.assertEqual([(h["body"], h["self"]) for h in history], [("오래된 글", False), ("내 답장", True), ("[코코] 흉내", False)])
        self.assertIn("skip old", self.bridge_log())
        self.assertTrue(own < prefixed)

    def test_reply_switch_off_records_only(self):
        self.write_policy(dict(self.POLICY, reply_enabled=False))
        self.notify("100", "이서연", "질문")
        self.quiet()
        self.assertEqual((self.calls(), self.pending_commands()), ([], 0))
        self.assertEqual(len(self.state()["history"]["d|chat:100"]), 1)
        self.assertIn("skip reply-disabled", self.bridge_log())

    def test_missing_policy_blocks_everything(self):
        self.policy_path.unlink()
        self.notify("100", "이서연", "질문")
        self.quiet()
        self.assertEqual((self.calls(), self.pending_commands()), ([], 0))

    def test_reply_modes_mention_and_none(self):
        chats = [dict(self.POLICY["chats"][0], reply="none"), dict(self.POLICY["chats"][1], reply="mention")]
        self.write_policy(dict(self.POLICY, chats=chats))
        self.notify("100", "이서연", "기록만 하는 방")
        self.notify("200", "하준", "이름을 부르지 않은 글")
        self.quiet()
        self.assertEqual(self.calls(), [])
        self.notify("200", "하준", "코코야 이건 답해 줘", tag="2")
        (command,) = self.phone()
        self.assertEqual(command["key"], KEY % ("200", "2"))
        self.assertEqual(len(self.calls()), 1)

    def test_owner_must_have_spoken_in_the_room(self):
        self.write_policy(dict(self.POLICY, owner_names=["이서연"]))
        self.notify("200", "하준", "소유자가 아직 말하지 않은 방")
        self.quiet()
        self.assertEqual(self.calls(), [])
        self.assertIn("record only (owner absent)", self.bridge_log())
        self.notify("200", "이서연", "소유자 발언", tag="2")
        self.phone()
        self.wait_for(lambda: self.state().get("seen"), what="owner turn")
        self.notify("200", "하준", "이제는 답한다", tag="3")
        self.phone()
        self.assertEqual(len(self.calls()), 2)

    def test_repeated_notification_is_answered_once(self):
        self.notify("100", "이서연", "같은 글")
        self.phone()
        self.wait_for(lambda: self.state().get("seen"), what="first turn")
        self.notify("100", "이서연", "같은 글")           # same key and text, reposted
        self.quiet()
        self.assertEqual(len(self.calls()), 1)


class HermesFailures(Base):
    def test_failures_never_become_replies(self):
        self.control({"exit": 1, "stderr": "provider failed\n"},
                     {"raw": "status line only\n"},
                     {"exit_code": 1, "text": "partial"},
                     {"raw": json.dumps({"type": "result", "text": "a", "exit_code": 0}) + "\n" +
                             json.dumps({"type": "result", "text": "b", "exit_code": 0}) + "\n"},
                     {"text": "   "},
                     {"text": "정상 답변", "session": "", "stderr": "session_id: from-stderr\n"})
        for index in range(5):
            self.notify("100", "이서연", "질문 %d" % index, tag=str(index))
            self.wait_for(lambda: len(self.calls()) == index + 1, what="hermes call %d" % index)
            self.quiet(1.5)
            self.assertEqual(self.pending_commands(), 0, index)
        self.assertEqual(self.bridge_log().count("hermes error"), 4)
        self.assertIn("empty reply, skipped", self.bridge_log())
        self.notify("100", "이서연", "마지막 질문", tag="9")
        (command,) = self.phone()
        self.assertEqual(command["text"], "정상 답변")
        self.wait_for(lambda: self.state().get("seen"), what="state")
        self.assertEqual(self.state()["sessions"]["d|chat:100"], "from-stderr")

    def test_unconfirmed_delivery_is_logged(self):
        self.notify("100", "이서연", "질문")
        self.phone(result="failed")
        self.wait_for(lambda: "delivery not confirmed" in self.bridge_log(), what="log line")
        self.assertIn("result=failed", self.bridge_log())


class Rooms(Base):
    POLICY = {"version": 1, "reply_enabled": True, "auto_allow_new_rooms": True, "owner_names": ["이서연"], "chats": []}

    def test_new_rooms_are_registered_and_named_after_their_speakers(self):
        self.notify("300", "하준", "초대했어요", group=True)
        self.wait_for(lambda: self.policy()["chats"], what="registration")
        (chat,) = self.policy()["chats"]
        self.assertEqual({k: chat[k] for k in ("device", "room", "chat_id", "allow_all_senders", "auto_named")},
                         {"device": "d", "room": "하준", "chat_id": "300", "allow_all_senders": True, "auto_named": True})
        self.assertRegex(chat["registered_at"], r"^\d{4}-\d\d-\d\dT\d\d:\d\d:\d\d[+-]\d{4}$")
        self.assertEqual(stat.S_IMODE(self.policy_path.stat().st_mode), 0o600)
        self.quiet()
        self.assertEqual(self.calls(), [])                         # the owner has not spoken yet
        self.notify("300", "이서연", "안녕", tag="2", group=True)
        self.phone()
        self.assertEqual(self.policy()["chats"][0]["room"], "이서연·하준")
        self.notify("300", "나", "에이전트 발화", tag="3", self=True)
        self.notify("300", "코코", "에이전트와 이름이 같은 사람", tag="4")
        self.phone()                                               # answered like anyone else, but not added to the room name
        self.quiet()
        policy = self.policy()
        self.assertEqual([c["room"] for c in policy["chats"]], ["이서연·하준"])
        self.assertEqual((policy["owner_names"], policy["auto_allow_new_rooms"], policy["reply_enabled"]), (["이서연"], True, True))
        log = self.bridge_log()
        self.assertIn("room registered 300 하준", log)
        self.assertIn("room renamed 300 하준 -> 이서연·하준", log)

    def test_rooms_without_a_room_id_are_not_registered(self):
        self.relay.req("/api/kakao/notify", dict(package="com.kakao.talk", key="selftest-1", body="설정 테스트",
                                                 time=int(time.time() * 1000), device="d", sender="테스트"))
        self.quiet()
        self.assertEqual(self.policy()["chats"], [])


class Photos(Base):
    JPEG = b"\xff\xd8\xff" + b"0" * 25_000

    def test_notification_image_is_attached_and_reused_in_the_same_room_only(self):
        import base64
        self.notify("100", "이서연", "사진입니다", image_b64=base64.b64encode(self.JPEG).decode())
        self.phone()
        self.wait_for(lambda: self.state().get("seen"), what="first turn")
        first = self.calls()[0]
        self.assertEqual(first[7], "--image")
        self.assertEqual(Path(first[8]).parent, self.relay.media)      # stored by the relay
        self.notify("200", "하준", "다른 방 질문")
        self.phone()
        self.wait_for(lambda: len(self.state().get("seen", [])) == 2, what="second turn")
        self.assertNotIn("--image", self.calls()[1])
        self.notify("100", "이서연", "이 사진 뭐야?", tag="2")
        self.phone()
        self.assertEqual(self.calls()[2][-2:], ["--image", first[8]])

    def test_photo_notification_pulls_the_room_cache_from_the_phone(self):
        now = time.time()
        (self.fake / "phone" / "aaaaaaaaaaaaaaaa").write_bytes(self.JPEG)
        (self.fake / "phone" / "bbbbbbbbbbbbbbbb").write_bytes(b"not an image" * 3000)
        (self.fake / "phone" / "cccccccccccccccc").write_bytes(self.JPEG)
        root = "/sdcard/Android/data/com.kakao.talk/contents/x/100/"
        (self.fake / "listing.txt").write_text("\n".join([
            "%.3f 25003 %sab/aaaaaaaaaaaaaaaa" % (now, root),
            "%.3f 36000 %sab/bbbbbbbbbbbbbbbb" % (now + 1, root),
            "%.3f 900 %sab/thumbnail" % (now + 2, root),
            "%.3f 25003 %sab/cccccccccccccccc" % (now - 3600, root),
            "garbage line"]) + "\n")
        self.notify("100", "이서연", "사진 2장을 보냈습니다.", time=int(now * 1000))
        self.phone()
        call = self.calls()[0]
        self.assertEqual(call[7], "--image")
        self.assertEqual(len(call), 9)
        image = Path(call[8])
        self.assertEqual((image.parent, image.name), (self.state_dir / "kakao-media", "kakao-%d-aaaaaaaaaaaa.jpg" % int(now)))
        self.assertEqual(stat.S_IMODE(image.stat().st_mode), 0o600)
        self.assertEqual(sorted(p.name for p in image.parent.iterdir()), [image.name])   # the non-image was removed
        adb = [json.loads(line) for line in (self.fake / "adb.jsonl").read_text().splitlines()]
        self.assertEqual(adb[0][:3], ["-s", "TESTSERIAL", "shell"])
        self.assertIn("/contents/*/100 ", adb[0][3])
        self.assertEqual(self.wait_for(lambda: self.state().get("seen") and self.state(), what="state")["media_cursor"], round(now, 3))

    def test_text_messages_never_read_the_phone(self):
        self.notify("100", "이서연", "사진 얘기지만 사진 알림은 아님")
        self.phone()
        self.assertFalse((self.fake / "adb.jsonl").exists())


class StateFile(Base):
    def test_state_survives_a_restart_without_repeating_replies(self):
        first = self.notify("100", "이서연", "질문")
        self.phone()
        self.wait_for(lambda: self.state().get("seen"), what="first turn")
        self.stop_bridge()
        state = self.state()
        state["cursor"] = 0                     # as if the cursor write was lost
        self.state_path.write_text(json.dumps(state, ensure_ascii=False), encoding="utf-8")
        self.start_bridge()
        self.quiet()
        self.assertEqual((len(self.calls()), self.pending_commands()), (1, 0))
        self.assertEqual(self.state()["seen"], [first])

    @rust_only
    def test_d1_idle_bridge_does_not_rewrite_its_state(self):
        self.notify("100", "이서연", "질문")
        self.phone()
        self.wait_for(lambda: self.state().get("seen"), what="first turn")
        self.quiet()                            # the reply recorded by the relay is read as one more message
        before = self.state_path.stat().st_mtime_ns
        time.sleep(1.5)
        self.assertEqual(self.state_path.stat().st_mtime_ns, before)


if __name__ == "__main__":
    unittest.main(verbosity=1)
