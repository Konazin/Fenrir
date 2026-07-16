# Fenrir QA UI — arquitetura e validação

## Arquitetura

```text
Vue 3 / uPlot (WebView, sem acesso ao host)
        │ invoke: fenrir_request(envelope)
Tauri 2 (valida socket, timeout e framing)
        │ UDS privado, FENRIR_IPC_V1, frame u32 + JSON ≤ 64 KiB
Fenrir daemon (peer UID, rate limit, validações e autoridade)
        │
runtime / policy / telemetry / journal / cgroup v2 / memory.low
```

O comando `fenrir daemon` cria o endpoint fixo `fenrir/fenrir.sock` no runtime do usuário. Diretório e socket são validados por tipo, owner e modo; o daemon verifica também o UID do peer. Cada conexão trata uma mensagem, facilitando reconexão sem estado de transporte. Requests têm timeout de 2 s, versão obrigatória, campos desconhecidos recusados, limite de 64 KiB, no máximo 16 conexões concorrentes, 80 requests/10 s e intervalo mínimo de 250 ms entre mutações.

O frontend não recebe APIs de shell ou filesystem do Tauri. Ele não lê `/proc`, não toca cgroups, não move processos, não calcula budget e não escolhe paths de exportação. PIDs, UIDs, identidade, session ID, lifecycle, compatibilidade, telemetria e opt-ins são revalidados no daemon.

## Comportamento da UI

- Polling coalescido a cada 1 s visível, 5 s minimizada e 10 s oculta; Critical/Emergency limita a espera a 2 s e falhas usam backoff limitado.
- Indicadores textuais para conectado, desconectado, stale, policy e saúde; cor é apenas redundante.
- O limite de histórico é fornecido pelo perfil 2/4/8 GiB do daemon. Ao ocultar, gráficos são desmontados e histórico/eventos visuais são limpos; a reabertura reconstrói somente dados recentes sem duplicar timestamps.
- Dashboard mostra memória/swap, PSI global e cgroup, policy, memória da sessão, `memory.low`, memória externa, OOM/faults e overhead do Fenrir.
- Sessão mostra journal, lifecycle, membership, rollback, plano e reservas. Apply exige todos os gates visíveis, sessão Running, telemetria saudável, conexão e frase exata; o daemon repete todos os gates.
- Diagnóstico mostra perfil, kernel/systemd/LSM/namespace, controllers, delegação, doctors, journal, IPC, tray/fallback, scan/CPU/fila e preferências explícitas de fechamento e login. A exportação é JSON sanitizado em arquivo 0600 escolhido pelo daemon.

## Validação executada

- Rust: 115 testes comuns aprovados; 4 testes que exigem cgroup delegado foram ignorados neste host.
- Frontend: lint, type-check, 18 testes Vitest e build Vite aprovados.
- Wrapper Tauri: 4 testes aprovados e bundle Debian criado.
- IPC real: snapshot, conexões sucessivas, versão inválida, request `RunShell`, Observe, Stop, Dry-run, inspeção de sessão, recusa de Apply sem opt-ins, SIGTERM e remoção do socket.
- Alvo manual: processo `sleep 120` descartável; o shell atual não foi usado.
- Screenshots: três telas reais renderizadas por Chromium em 1366×768.

O teste manual de escrita/restauração de 256 MiB não foi repetido neste host porque não há subtree cgroup delegada. A suíte de `memory.low` cobre apply verificado, gates, crash recovery e restore idempotente; o fluxo real delegado permanece em `tests/delegated_cgroup.rs` para execução em um escopo apropriado.

## Consumo aproximado

O bundle de produção tem cerca de 155 KiB de JavaScript (60 KiB gzip) e 18 KiB de CSS (5 KiB gzip). Na matriz curta atual, o daemon ficou em cerca de 6,2 MiB RSS, abaixo de 0,1% de CPU e com fila 1. Consulte [`vm-validation/current-host.md`](vm-validation/current-host.md) para números abertos/ocultos/encerrados e as limitações da janela de startup.

## Bundle deste host

Backend, frontend e wrapper Tauri compilaram neste host. O artefato final é `ui/src-tauri/target/release/bundle/deb/Fenrir Game Session Console_0.1.0_amd64.deb`. A validação de clique/reabertura em KDE e a matriz de VMs reais continuam pendentes; não são substituídas pelo ensaio GTK local.
