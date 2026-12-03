#!/usr/bin/env sh
# Regenerate yapbot/_proto/gateway_pb2.py from the wire schema. Run from
# client/bots/python after changing server/proto/proto/yap/v1/gateway.proto:

set -eu
cd "$(dirname "$0")"
rm -rf .protoc-out
python -m grpc_tools.protoc -I ../../../server/proto/proto --python_out .protoc-out \
  ../../../server/proto/proto/yap/v1/gateway.proto
cp .protoc-out/yap/v1/gateway_pb2.py yapbot/_proto/gateway_pb2.py
rm -rf .protoc-out
