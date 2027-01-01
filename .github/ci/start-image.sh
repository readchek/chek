#!/usr/bin/env bash
# Starts a Chek image and checks that it serves the health check and the admin
# panel. Docker picks the port, since the maintainer's server may be using 8080.
# Usage: start-image.sh <image>
set -euo pipefail

container=$(docker run --detach --publish 127.0.0.1::8080 "$1")
trap 'docker rm --force --volumes "$container" > /dev/null' EXIT
address=$(docker port "$container" 8080/tcp)

for _ in $(seq 60); do
	if curl -fsS "http://$address/health" 2> /dev/null; then
		# The admin panel is bundled and its screens get its page.
		if curl -fsS "http://$address/admin/libraries" | grep 'id="root"' > /dev/null; then
			exit 0
		fi
		echo "::error::$1 started, but /admin/libraries isn't the admin panel."
		docker logs "$container"
		exit 1
	fi
	sleep 0.5
done
echo "::error::$1 didn't answer /health within 30 seconds."
docker logs "$container"
exit 1
