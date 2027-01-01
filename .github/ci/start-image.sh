#!/usr/bin/env bash
# Starts a Chek image and checks that it serves the health check and the admin
# panel. Docker picks the port, so it also works where 8080 is taken.
# Usage: start-image.sh <image>
set -euo pipefail

container=$(docker run --detach --publish 127.0.0.1::8080 "$1")
trap 'docker rm --force --volumes "$container" > /dev/null' EXIT
# A server that stops at once has no port any more, and its log says why.
if ! address=$(docker port "$container" 8080/tcp); then
	echo "::error::$1 stopped as soon as it started."
	docker logs "$container"
	exit 1
fi

# The browser image downloads its browser first, so it gets longer than the
# default image needs.
deadline=$((SECONDS + 120))
while ((SECONDS < deadline)); do
	if curl -fsS --max-time 5 "http://$address/health" 2> /dev/null; then
		# The admin panel is bundled and its screens get its page.
		if curl -fsS "http://$address/admin/libraries" --max-time 5 | grep 'id="root"' > /dev/null; then
			# The server falls back to stock Chromium without saying so here.
			if docker logs "$container" 2>&1 | grep "couldn't install"; then
				echo "::warning::$1 started without the browser its entrypoint downloads."
			fi
			exit 0
		fi
		echo "::error::$1 started, but /admin/libraries isn't the admin panel."
		docker logs "$container"
		exit 1
	fi
	[[ $(docker inspect --format '{{.State.Running}}' "$container") == true ]] || break
	sleep 0.2
done
echo "::error::$1 stopped, or didn't answer /health within 2 minutes."
docker logs "$container"
exit 1
