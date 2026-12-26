FROM python:3.12-slim
WORKDIR /app
COPY requirements.txt .
RUN --mount=type=secret,id=proxy_ca PIP_CERT=/etc/ssl/certs/ca-certificates.crt; if [ -f /run/secrets/proxy_ca ]; then PIP_CERT=/run/secrets/proxy_ca; fi; export PIP_CERT; pip install --no-cache-dir -r requirements.txt
COPY --chmod=644 autoposter/*.py ./autoposter/
RUN chmod 755 autoposter
COPY --chmod=644 bot.py ./
USER 65532:65532
ENV PYTHONUNBUFFERED=1 PYTHONDONTWRITEBYTECODE=1
HEALTHCHECK --interval=30s --timeout=10s CMD python -c "import os, urllib.request; urllib.request.urlopen('http://127.0.0.1:'+os.getenv('PORT','3000')+'/health', timeout=8)"
CMD ["python","bot.py"]
