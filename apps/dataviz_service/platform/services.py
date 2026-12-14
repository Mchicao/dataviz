
from __future__ import annotations

import logging
import secrets
import threading
import uuid
from datetime import timedelta
from operator import index
from typing import Any

from apps.dataviz_service.contracts import (
    AccessDeniedError,
    RequestContext,
    ResourceNotFoundError,
    Scope,
    check_authorization,
)
from apps.dataviz_service.platform.clocks import Clock, SystemClock
from apps.dataviz_service.platform.contracts import (
    AlertChannel,
    AlertEvent,
    AlertSeverity,
    AlertTargetType,
    AlertTrigger,
    ApiQuota,
    EmbedTargetType,
    EmbedToken,
    QuotaExceededError,
    RefreshFrequency,
    RefreshRun,
    RefreshRunStatus,
    RefreshSchedule,
    Subscription,
    TokenRevokedError,
)
from apps.dataviz_service.platform.sinks import LoggingSink, MessageSink
from apps.dataviz_service.rust_ops_engine import (
    dispatch,
    microseconds_between,
    result_as,
    text,
)

logger = logging.getLogger("dataviz_service.platform.services")


def _new_id(prefix: str) -> str:
    return f"{prefix}-{uuid.uuid4()}"


def _require_resource_tenant(resource_tenant_id: str) -> str:
    if not resource_tenant_id or not resource_tenant_id.strip():
        raise ValueError("Resource tenant_id must not be empty")
    return resource_tenant_id.strip()


def compute_next_run(
    frequency: RefreshFrequency,
    *,
    hour_of_day: int,
    day_of_week: int,
    from_time: Any,
) -> Any | None:
    def fields() -> dict[str, Any]:
        if frequency == RefreshFrequency.MANUAL:
            return {"frequency": frequency}
        if frequency == RefreshFrequency.HOURLY:
            return {"frequency": frequency, "current_hour": from_time.hour}
        hour = index(hour_of_day)
        if not 0 <= hour < 24:
            from_time.replace(hour=hour)
        return {
            "frequency": frequency,
            "hour": hour,
            "day": day_of_week % 7 if frequency != RefreshFrequency.DAILY else 0,
            "current_hour": from_time.hour,
            "weekday": from_time.weekday() if frequency != RefreshFrequency.DAILY else 0,
        }

    def decode(value: Any) -> Any | None:
        if value is None:
            return None
        hour, days, hours, add_delta = result_as(value, list)
        candidate = from_time.replace(
            hour=result_as(hour, int), minute=0, second=0, microsecond=0
        )
        if result_as(add_delta, bool):
            candidate += timedelta(days=result_as(days, int), hours=result_as(hours, int))
        return candidate

    return dispatch(
        "next_schedule",
        fields,
        lambda: _compute_next_run(frequency, hour_of_day, day_of_week, from_time),
        decode,
    )


def _compute_next_run(
    frequency: RefreshFrequency, hour_of_day: int, day_of_week: int, from_time: Any,
) -> Any | None:
    if frequency == RefreshFrequency.MANUAL:
        return None

    if frequency == RefreshFrequency.HOURLY:
        next_hour = from_time.replace(minute=0, second=0, microsecond=0) + timedelta(hours=1)
        return next_hour

    candidate = from_time.replace(hour=hour_of_day, minute=0, second=0, microsecond=0)
    if candidate <= from_time:
        candidate = candidate + timedelta(days=1)

    if frequency == RefreshFrequency.DAILY:
        return candidate

    days_ahead = (day_of_week - candidate.weekday()) % 7
    if days_ahead == 0 and candidate <= from_time:
        days_ahead = 7
    return candidate + timedelta(days=days_ahead)


def _schedule_due(schedule: RefreshSchedule, now: Any) -> bool:
    next_run = schedule.next_run_at
    return dispatch(
        "schedule_due",
        lambda: {
            "enabled": schedule.enabled,
            "delta": microseconds_between(next_run, now)
            if schedule.enabled and next_run is not None else None,
        },
        lambda: schedule.enabled and next_run is not None and next_run <= now,
        lambda value: result_as(value, bool),
    )


class RefreshScheduler:

    def __init__(
        self,
        *,
        clock: Clock | None = None,
        refresh_runner: Any | None = None,
    ) -> None:
        self._clock: Clock = clock if clock is not None else SystemClock()
        self._schedules: dict[str, dict[str, RefreshSchedule]] = {}
        self._runs: dict[str, dict[str, RefreshRun]] = {}
        self._refresh_runner = refresh_runner
        self._schedule_lock = threading.RLock()

    def create_schedule(
        self,
        ctx: RequestContext,
        *,
        project_id: str,
        dataset_id: str,
        frequency: RefreshFrequency,
        hour_of_day: int = 0,
        day_of_week: int = 0,
        enabled: bool = True,
    ) -> RefreshSchedule:
        check_authorization(ctx, {Scope.WRITE}, ctx.tenant_id)
        now = self._clock()
        next_run = (
            None
            if frequency == RefreshFrequency.MANUAL
            else compute_next_run(
                frequency,
                hour_of_day=hour_of_day,
                day_of_week=day_of_week,
                from_time=now,
            )
        )
        schedule = RefreshSchedule(
            id=_new_id("sched"),
            tenant_id=ctx.tenant_id,
            project_id=project_id,
            dataset_id=dataset_id,
            frequency=frequency,
            hour_of_day=hour_of_day,
            day_of_week=day_of_week,
            enabled=enabled,
            next_run_at=next_run,
            created_at=now,
            updated_at=now,
        )
        self._schedules.setdefault(ctx.tenant_id, {})[schedule.id] = schedule
        logger.info(
            "created refresh schedule tenant=%s schedule=%s frequency=%s next_run_at=%s",
            ctx.tenant_id,
            schedule.id,
            frequency.value,
            next_run,
        )
        return schedule

    def list_schedules(self, ctx: RequestContext) -> list[RefreshSchedule]:
        check_authorization(ctx, {Scope.READ}, ctx.tenant_id)
        return list(self._schedules.get(ctx.tenant_id, {}).values())

    def get_schedule(self, ctx: RequestContext, schedule_id: str) -> RefreshSchedule:
        check_authorization(ctx, {Scope.READ}, ctx.tenant_id)
        bucket = self._schedules.get(ctx.tenant_id, {})
        if schedule_id not in bucket:
            raise ResourceNotFoundError("RefreshSchedule", schedule_id)
        return bucket[schedule_id]

    def disable_schedule(self, ctx: RequestContext, schedule_id: str) -> RefreshSchedule:
        return self._patch_schedule(ctx, schedule_id, enabled=False)

    def enable_schedule(self, ctx: RequestContext, schedule_id: str) -> RefreshSchedule:
        check_authorization(ctx, {Scope.WRITE}, ctx.tenant_id)
        with self._schedule_lock:
            bucket = self._schedules.get(ctx.tenant_id, {})
            if schedule_id not in bucket:
                raise ResourceNotFoundError("RefreshSchedule", schedule_id)
            current = bucket[schedule_id]
            now = self._clock()
            next_run = (
                None
                if current.frequency == RefreshFrequency.MANUAL
                else compute_next_run(
                    current.frequency,
                    hour_of_day=current.hour_of_day,
                    day_of_week=current.day_of_week,
                    from_time=now,
                )
            )
            updated = current.model_copy(
                update={
                    "enabled": True,
                    "next_run_at": next_run,
                    "updated_at": now,
                }
            )
            bucket[schedule_id] = updated
            return updated

    def delete_schedule(self, ctx: RequestContext, schedule_id: str) -> None:
        check_authorization(ctx, {Scope.WRITE}, ctx.tenant_id)
        with self._schedule_lock:
            self._schedules.get(ctx.tenant_id, {}).pop(schedule_id, None)

    def _patch_schedule(
        self, ctx: RequestContext, schedule_id: str, **changes: Any
    ) -> RefreshSchedule:
        check_authorization(ctx, {Scope.WRITE}, ctx.tenant_id)
        with self._schedule_lock:
            bucket = self._schedules.get(ctx.tenant_id, {})
            if schedule_id not in bucket:
                raise ResourceNotFoundError("RefreshSchedule", schedule_id)
            current = bucket[schedule_id]
            updates = dict(changes)
            updates["updated_at"] = self._clock()
            updated = current.model_copy(update=updates)
            bucket[schedule_id] = updated
            return updated

    def compute_due(self, ctx: RequestContext, now: Any | None = None) -> list[RefreshSchedule]:
        check_authorization(ctx, {Scope.READ}, ctx.tenant_id)
        effective = now if now is not None else self._clock()
        due: list[RefreshSchedule] = []
        for schedule in self._schedules.get(ctx.tenant_id, {}).values():
            if _schedule_due(schedule, effective):
                due.append(schedule)
        return due

    def trigger_refresh(
        self,
        ctx: RequestContext,
        schedule_id: str,
    ) -> RefreshRun:
        check_authorization(ctx, {Scope.RUN}, ctx.tenant_id)
        with self._schedule_lock:
            bucket = self._schedules.get(ctx.tenant_id, {})
            schedule = bucket.get(schedule_id)
            if schedule is None:
                raise ResourceNotFoundError("RefreshSchedule", schedule_id)
        started_at = self._clock()

        run_id = _new_id("run")
        run = RefreshRun(
            id=run_id,
            schedule_id=schedule_id,
            tenant_id=ctx.tenant_id,
            status=RefreshRunStatus.RUNNING,
            started_at=started_at,
        )
        self._runs.setdefault(ctx.tenant_id, {})[run_id] = run

        error_message: str | None = None
        try:
            if self._refresh_runner is not None:
                error_message = self._refresh_runner(ctx, schedule)
        except Exception:
            logger.exception(
                "refresh_runner raised for tenant=%s schedule=%s", ctx.tenant_id, schedule_id
            )
            error_message = "Refresh runner raised an unexpected error."

        completed_at = self._clock()
        failed = error_message is not None
        status = RefreshRunStatus(text(
            "schedule_completion",
            lambda: RefreshRunStatus.FAILED.value if failed else RefreshRunStatus.COMPLETED.value,
            failed=failed,
        ))
        completion: dict[str, object] = {"status": status, "completed_at": completed_at}
        if failed:
            completion["error_message"] = error_message
        finished = run.model_copy(update=completion)
        self._runs[ctx.tenant_id][run_id] = finished

        next_run = (
            None
            if schedule.frequency == RefreshFrequency.MANUAL
            else compute_next_run(
                schedule.frequency,
                hour_of_day=schedule.hour_of_day,
                day_of_week=schedule.day_of_week,
                from_time=started_at,
            )
        )
        updates: dict[str, object] = {
            "next_run_at": next_run,
            "updated_at": completed_at,
        }
        if error_message is None:
            updates["last_run_at"] = completed_at
        with self._schedule_lock:
            if bucket.get(schedule_id) is schedule:
                bucket[schedule_id] = schedule.model_copy(update=updates)
        logger.info(
            "refresh executed tenant=%s schedule=%s run=%s status=%s",
            ctx.tenant_id,
            schedule_id,
            run_id,
            finished.status.value,
        )
        return finished

    def tick(self, ctx: RequestContext) -> list[RefreshRun]:
        check_authorization(ctx, {Scope.RUN}, ctx.tenant_id)
        due = self.compute_due(ctx)
        runs: list[RefreshRun] = []
        for schedule in due:
            runs.append(self.trigger_refresh(ctx, schedule.id))
        return runs

    def list_runs(self, ctx: RequestContext, schedule_id: str | None = None) -> list[RefreshRun]:
        check_authorization(ctx, {Scope.READ}, ctx.tenant_id)
        runs = list(self._runs.get(ctx.tenant_id, {}).values())
        if schedule_id is not None:
            runs = [r for r in runs if r.schedule_id == schedule_id]
        return runs


class AlertService:

    def __init__(self, *, sink: MessageSink | None = None, clock: Clock | None = None) -> None:
        self._sink: MessageSink = sink if sink is not None else LoggingSink()
        self._clock: Clock = clock if clock is not None else SystemClock()
        self._events: dict[str, list[AlertEvent]] = {}

    def emit(
        self,
        ctx: RequestContext,
        *,
        subscription: Subscription,
        message: str,
        payload: dict[str, object] | None = None,
    ) -> AlertEvent:
        check_authorization(ctx, {Scope.READ}, ctx.tenant_id)
        if subscription.tenant_id != ctx.tenant_id:
            raise AccessDeniedError("Cannot emit alert for a subscription owned by another tenant.")
        now = self._clock()
        event = AlertEvent(
            id=_new_id("alert"),
            tenant_id=ctx.tenant_id,
            subscription_id=subscription.id,
            target_type=subscription.target_type,
            target_id=subscription.target_id,
            trigger=subscription.trigger,
            severity=subscription.severity,
            message=message,
            payload=payload or {},
            created_at=now,
        )
        self._events.setdefault(ctx.tenant_id, []).append(event)
        try:
            self._sink.send(event, subscription)
        except Exception:
            logger.exception(
                "alert sink failed tenant=%s subscription=%s event=%s",
                ctx.tenant_id,
                subscription.id,
                event.id,
            )
        return event

    def list_events(
        self,
        ctx: RequestContext,
        *,
        subscription_id: str | None = None,
        target_id: str | None = None,
    ) -> list[AlertEvent]:
        check_authorization(ctx, {Scope.READ}, ctx.tenant_id)
        events = list(self._events.get(ctx.tenant_id, []))
        if subscription_id is not None:
            events = [e for e in events if e.subscription_id == subscription_id]
        if target_id is not None:
            events = [e for e in events if e.target_id == target_id]
        return events


class SubscriptionService:

    def __init__(
        self,
        *,
        alert_service: AlertService,
        clock: Clock | None = None,
    ) -> None:
        self._alerts = alert_service
        self._clock: Clock = clock if clock is not None else SystemClock()
        self._subs: dict[str, dict[str, Subscription]] = {}

    def create_subscription(
        self,
        ctx: RequestContext,
        *,
        principal_id: str,
        target_type: AlertTargetType,
        target_id: str,
        trigger: AlertTrigger,
        channel: AlertChannel,
        destination: str,
        severity: AlertSeverity = AlertSeverity.INFO,
        threshold_expression: str | None = None,
        enabled: bool = True,
    ) -> Subscription:
        check_authorization(ctx, {Scope.WRITE}, ctx.tenant_id)
        subscription = Subscription(
            id=_new_id("sub"),
            tenant_id=ctx.tenant_id,
            principal_id=principal_id,
            target_type=target_type,
            target_id=target_id,
            trigger=trigger,
            severity=severity,
            channel=channel,
            destination=destination,
            threshold_expression=threshold_expression,
            enabled=enabled,
            created_at=self._clock(),
        )
        self._subs.setdefault(ctx.tenant_id, {})[subscription.id] = subscription
        return subscription

    def list_subscriptions(
        self,
        ctx: RequestContext,
        *,
        target_id: str | None = None,
        trigger: AlertTrigger | None = None,
    ) -> list[Subscription]:
        check_authorization(ctx, {Scope.READ}, ctx.tenant_id)
        items = list(self._subs.get(ctx.tenant_id, {}).values())
        if target_id is not None:
            items = [s for s in items if s.target_id == target_id]
        if trigger is not None:
            items = [s for s in items if s.trigger == trigger]
        return items

    def get_subscription(self, ctx: RequestContext, subscription_id: str) -> Subscription:
        check_authorization(ctx, {Scope.READ}, ctx.tenant_id)
        bucket = self._subs.get(ctx.tenant_id, {})
        if subscription_id not in bucket:
            raise ResourceNotFoundError("Subscription", subscription_id)
        return bucket[subscription_id]

    def disable_subscription(self, ctx: RequestContext, subscription_id: str) -> Subscription:
        check_authorization(ctx, {Scope.WRITE}, ctx.tenant_id)
        bucket = self._subs.get(ctx.tenant_id, {})
        if subscription_id not in bucket:
            raise ResourceNotFoundError("Subscription", subscription_id)
        current = bucket[subscription_id]
        updated = current.model_copy(update={"enabled": False})
        bucket[subscription_id] = updated
        return updated

    def delete_subscription(self, ctx: RequestContext, subscription_id: str) -> None:
        check_authorization(ctx, {Scope.WRITE}, ctx.tenant_id)
        self._subs.get(ctx.tenant_id, {}).pop(subscription_id, None)

    def _matching(
        self, ctx: RequestContext, *, trigger: AlertTrigger, target_id: str
    ) -> list[Subscription]:
        items = list(self._subs.get(ctx.tenant_id, {}).values())
        indices = dispatch(
            "matching_rules",
            lambda: {
                "rules": [(s.enabled, s.trigger, s.target_id) for s in items],
                "trigger": trigger,
                "target": target_id,
            },
            lambda: [
                index for index, s in enumerate(items)
                if s.enabled and s.trigger == trigger and s.target_id == target_id
            ],
            lambda value: result_as(value, list),
        )
        return [items[result_as(index, int)] for index in indices]

    def notify_refresh_completed(
        self,
        ctx: RequestContext,
        *,
        target_id: str,
        run: RefreshRun,
    ) -> list[AlertEvent]:
        check_authorization(ctx, {Scope.READ}, ctx.tenant_id)
        events: list[AlertEvent] = []
        for sub in self._matching(ctx, trigger=AlertTrigger.DATA_REFRESHED, target_id=target_id):
            event = self._alerts.emit(
                ctx,
                subscription=sub,
                message=f"Refresh for {target_id} completed (run {run.id}).",
                payload={"run_id": run.id, "status": run.status.value},
            )
            events.append(event)
        return events

    def notify_refresh_failed(
        self,
        ctx: RequestContext,
        *,
        target_id: str,
        run: RefreshRun,
    ) -> list[AlertEvent]:
        check_authorization(ctx, {Scope.READ}, ctx.tenant_id)
        events: list[AlertEvent] = []
        for sub in self._matching(ctx, trigger=AlertTrigger.REFRESH_FAILED, target_id=target_id):
            event = self._alerts.emit(
                ctx,
                subscription=sub,
                message=f"Refresh for {target_id} failed: {run.error_message or 'unknown error'}.",
                payload={"run_id": run.id, "error_message": run.error_message},
            )
            events.append(event)
        return events


class EmbedTokenService:

    DEFAULT_TTL_SECONDS = 600
    MAX_TTL_SECONDS = 3600

    def __init__(
        self,
        *,
        clock: Clock | None = None,
        default_ttl_seconds: int = DEFAULT_TTL_SECONDS,
        max_ttl_seconds: int = MAX_TTL_SECONDS,
    ) -> None:
        if default_ttl_seconds <= 0 or max_ttl_seconds <= 0:
            raise ValueError("TTL values must be positive")
        if default_ttl_seconds > max_ttl_seconds:
            raise ValueError("default_ttl_seconds cannot exceed max_ttl_seconds")
        self._clock: Clock = clock if clock is not None else SystemClock()
        self._default_ttl = default_ttl_seconds
        self._max_ttl = max_ttl_seconds
        self._tokens: dict[str, EmbedToken] = {}

    def issue(
        self,
        ctx: RequestContext,
        *,
        target_type: EmbedTargetType,
        target_id: str,
        ttl_seconds: int | None = None,
    ) -> EmbedToken:
        check_authorization(ctx, {Scope.READ}, ctx.tenant_id)
        ttl = ttl_seconds if ttl_seconds is not None else self._default_ttl
        if ttl <= 0:
            raise ValueError("ttl_seconds must be positive")
        if ttl > self._max_ttl:
            raise ValueError(f"ttl_seconds exceeds maximum of {self._max_ttl}")
        now = self._clock()
        token = EmbedToken(
            token=secrets.token_urlsafe(32),
            tenant_id=ctx.tenant_id,
            target_type=target_type,
            target_id=target_id,
            issued_at=now,
            expires_at=now + timedelta(seconds=ttl),
            issued_by=_principal_id(ctx),
        )
        self._tokens[token.token] = token
        logger.info(
            "embed token issued tenant=%s target=%s/%s expires_at=%s",
            ctx.tenant_id,
            target_type.value,
            target_id,
            token.expires_at,
        )
        return token

    def validate(self, token_string: str) -> EmbedToken:
        record = self._tokens.get(token_string)
        if record is None:
            raise TokenRevokedError("Embedding token is unknown.")
        if record.revoked:
            raise TokenRevokedError("Embedding token has been revoked.")
        if record.expires_at <= self._clock():
            raise TokenRevokedError("Embedding token has expired.")
        return record

    def revoke(self, token_string: str) -> EmbedToken:
        record = self._tokens.get(token_string)
        if record is None:
            raise TokenRevokedError("Embedding token is unknown.")
        if record.revoked:
            return record
        revoked = record.model_copy(update={"revoked": True})
        self._tokens[token_string] = revoked
        logger.info(
            "embed token revoked tenant=%s target=%s/%s",
            revoked.tenant_id,
            revoked.target_type.value,
            revoked.target_id,
        )
        return revoked


def _principal_id(ctx: RequestContext) -> str:
    return ctx.tenant_id


class ApiQuotaService:

    DEFAULT_QUOTA = ApiQuota(
        tenant_id="__default__",
        requests_per_minute=120,
        requests_per_day=10_000,
        concurrent_jobs=3,
    )

    def __init__(self, *, clock: Clock | None = None) -> None:
        self._clock: Clock = clock if clock is not None else SystemClock()
        self._quotas: dict[str, ApiQuota] = {}
        self._usage: dict[str, dict[str, Any]] = {}
        self._inflight: dict[str, set[str]] = {}

    def set_quota(self, ctx: RequestContext, quota: ApiQuota) -> ApiQuota:
        check_authorization(ctx, {Scope.ADMIN}, ctx.tenant_id)
        if quota.tenant_id != ctx.tenant_id:
            raise AccessDeniedError("Quota tenant_id must match the caller's tenant.")
        self._quotas[ctx.tenant_id] = quota
        return quota

    def get_quota(self, ctx: RequestContext) -> ApiQuota:
        check_authorization(ctx, {Scope.READ}, ctx.tenant_id)
        return self._quotas.get(ctx.tenant_id, self.DEFAULT_QUOTA)

    def check_and_consume(self, ctx: RequestContext) -> None:
        check_authorization(ctx, set(), ctx.tenant_id)
        quota = self.get_quota(ctx)
        now = self._clock()
        minute_key = now.strftime("%Y-%m-%dT%H:%M")
        day_key = now.strftime("%Y-%m-%d")

        bucket = self._usage.get(ctx.tenant_id)
        if bucket is None:
            bucket = {
                "minute_key": minute_key,
                "minute_count": 0,
                "day_key": day_key,
                "day_count": 0,
            }
            self._usage[ctx.tenant_id] = bucket

        if bucket["minute_key"] != minute_key:
            bucket["minute_key"] = minute_key
            bucket["minute_count"] = 0
        if bucket["day_key"] != day_key:
            bucket["day_key"] = day_key
            bucket["day_count"] = 0

        if quota.requests_per_minute != 0 and bucket["minute_count"] >= quota.requests_per_minute:
            raise QuotaExceededError(
                f"Per-minute request quota exceeded ({quota.requests_per_minute}/min)."
            )
        if quota.requests_per_day != 0 and bucket["day_count"] >= quota.requests_per_day:
            raise QuotaExceededError(
                f"Daily request quota exceeded ({quota.requests_per_day}/day)."
            )

        bucket["minute_count"] += 1
        bucket["day_count"] += 1

    def get_usage(self, ctx: RequestContext) -> dict[str, Any]:
        check_authorization(ctx, {Scope.READ}, ctx.tenant_id)
        bucket = self._usage.get(ctx.tenant_id)
        if bucket is None:
            return {"minute_count": 0, "day_count": 0, "inflight_jobs": 0}
        inflight = self._inflight.get(ctx.tenant_id, set())
        return {
            "minute_key": bucket["minute_key"],
            "minute_count": bucket["minute_count"],
            "day_key": bucket["day_key"],
            "day_count": bucket["day_count"],
            "inflight_jobs": len(inflight),
        }

    def acquire_job(self, ctx: RequestContext, job_id: str) -> None:
        check_authorization(ctx, {Scope.RUN}, ctx.tenant_id)
        quota = self.get_quota(ctx)
        active = self._inflight.setdefault(ctx.tenant_id, set())
        if job_id in active:
            return
        if quota.concurrent_jobs != 0 and len(active) >= quota.concurrent_jobs:
            raise QuotaExceededError(f"Concurrent job quota reached ({quota.concurrent_jobs}).")
        active.add(job_id)

    def release_job(self, ctx: RequestContext, job_id: str) -> None:
        check_authorization(ctx, {Scope.RUN}, ctx.tenant_id)
        self._inflight.get(ctx.tenant_id, set()).discard(job_id)
