
from starlette.datastructures import MutableHeaders
from starlette.types import ASGIApp, Message, Receive, Scope, Send


class PrivateAPIMiddleware:
    def __init__(self, app: ASGIApp) -> None:
        self.app = app

    async def __call__(self, scope: Scope, receive: Receive, send: Send) -> None:
        async def send_private(message: Message) -> None:
            if message["type"] == "http.response.start":
                headers = MutableHeaders(scope=message)
                headers["Cache-Control"] = "private, no-store"
                if "authorization" not in {part.strip().lower() for part in headers.get("Vary", "").split(",")}:
                    headers.add_vary_header("Authorization")
            await send(message)

        private = scope["type"] == "http" and scope.get("path", "").startswith("/api/")
        await self.app(scope, receive, send_private if private else send)
