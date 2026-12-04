FROM python:3.13-slim
RUN pip install --no-cache-dir aiohttp==3.14.5
WORKDIR /app
COPY relay.py .
USER 65532:65532
CMD ["python", "-B", "relay.py"]
