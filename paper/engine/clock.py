"""Injectable clock for funding timestamp tests."""
from __future__ import annotations

from datetime import datetime, timezone
from zoneinfo import ZoneInfo

BJT = ZoneInfo("Asia/Shanghai")
PT = ZoneInfo("America/Los_Angeles")


class Clock:
    def __init__(self, now_ms: int | None = None) -> None:
        self._frozen = now_ms

    def set(self, now_ms: int | None) -> None:
        self._frozen = now_ms

    def now_ms(self) -> int:
        if self._frozen is not None:
            return int(self._frozen)
        return int(datetime.now(tz=timezone.utc).timestamp() * 1000)

    def now_utc(self) -> datetime:
        return datetime.fromtimestamp(self.now_ms() / 1000.0, tz=timezone.utc)


def format_times(ms: int) -> dict[str, str | int]:
    n = datetime.fromtimestamp(int(ms) / 1000.0, tz=timezone.utc)
    return {
        "unix_ms": int(ms),
        "utc": n.strftime("%Y-%m-%d %H:%M:%S UTC"),
        "bjt": n.astimezone(BJT).strftime("%Y-%m-%d %H:%M:%S 北京时间 UTC+8"),
        "pt": n.astimezone(PT).strftime("%Y-%m-%d %H:%M:%S 太平洋时间 %Z"),
    }
