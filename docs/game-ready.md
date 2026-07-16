# Validação game-ready

## Fluxo entregue

1. Instale o daemon com `fenrir service install`; o comando não habilita nem inicia a unidade.
2. Inicie com `fenrir service start` e abra o Fenrir Game Session Console.
3. Selecione um processo do usuário. Prováveis jogos e Wine/Proton aparecem primeiro e recebem badge; o daemon revalida UID, identidade, thread de kernel e processos protegidos.
4. Use **Safe** para Observe em 1 s ou **Balanced** para simulação adaptativa. Ambos fazem zero escrita de cgroup.
5. **Experimental** exige Compatibility Full, todos os opt-ins, confirmação exata vinculada ao PID e sessão Active. Ele nunca aplica automaticamente.
6. Na tela Sessões, solicite o plano. A aplicação manual passa pelo mutation worker que detém o lock, grava journal, revalida, escreve e verifica. O primeiro incremento configurado deve estar entre 1 e 256 MiB.
7. Restaure manualmente ou encerre o processo/sessão. O runtime finaliza o rollback antes de salvar o relatório sanitizado.
8. Consulte e exporte o `FENRIR_SESSION_REPORT_V1` pela UI. Os arquivos são `0600`, não sobrescrevem relatórios existentes e omitem hostname, usuário, home, comando completo e caminhos pessoais.

## Serviço e recuperação

A unidade em `systemd/fenrir-daemon.service` é de usuário, usa `Restart=on-failure`, `SIGTERM`, `UMask=0077`, diretório de runtime `0700` e `NoNewPrivileges`. `service install` materializa o caminho absoluto do executável em `~/.config/systemd/user` com modo `0600`; symlinks e unidades de outro UID são recusados.

O daemon remove somente um socket antigo que seja realmente socket e pertença ao UID atual. Journals e relatórios ficam fora do arquivo do socket e sobrevivem ao restart. A UI mantém o último snapshot marcado como desatualizado, faz backoff até 8 s e volta ao polling de 1 s após reconectar. A lista de journals é recarregável e não cria uma segunda sessão.

Validação executada no systemd de usuário real:

```text
install → active → restart → active → stop → inactive → uninstall
```

A unidade foi removida depois do teste. `status` também retorna de forma legível quando a unidade está inativa.

Também foi executado um cenário Balanced descartável: UI fechada → runtime ainda ativo → daemon encerrado por SIGKILL → novo daemon removeu o socket antigo → journal apareceu uma única vez → UI reabriu → recovery dry-run do ID exato concluiu. Não restaram processos do cenário.

## Active experimental

As proteções existentes continuam cumulativas: modo Active no cgroup, runtime Active habilitado, opt-ins experimentais de execução/movimento/escrita, telemetria saudável, cgroup de sessão validado, lock exclusivo e Compatibility Full. A confirmação de início é `INICIAR EXPERIMENTAL <PID>`; a confirmação de escrita é `APLICAR <session-id>`.

O endpoint de aplicação recusa qualquer journal histórico ou sessão Safe/Balanced: é obrigatório existir um runtime Experimental em execução com o mesmo session ID. O planner é recalculado no backend imediatamente antes da mutação. O resultado verificado e a restauração entram no relatório, inclusive quando a alteração ocorre entre duas amostras de 1 s.

Nenhum controle `memory.min`, `memory.high`, `memory.max`, freeze, kill ou `drop_caches` foi adicionado.

## Empacotamento

Com Rust 1.88:

```bash
cd ui
RUSTUP_TOOLCHAIN=1.88.0 npm run tauri build
```

Artefato gerado:

```text
ui/src-tauri/target/release/bundle/deb/Fenrir Game Session Console_0.1.0_amd64.deb
```

O `.deb` contém desktop entry, metadata, dependências GTK/WebKit e ícones rasterizados a partir do SVG versionado. A tentativa adicional de AppImage não é alvo do bundle porque o empacotador precisa de uma operação de filesystem recusada pelo runner somente-leitura; Debian é o alvo Linux validado. O daemon é um binário separado, pois o console nunca instala ou inicia serviço implicitamente.

## Medição reproduzível

`scripts/measure-game-ready.sh` abre daemon release, UI Tauri release e um `sleep` descartável, inicia Safe via IPC e coleta uma linha por segundo. O alvo nunca é o shell. O trap sempre solicita stop e encerra os três processos.

```bash
./scripts/measure-game-ready.sh 600 docs/game-ready-measurement.tsv
```

Resultado de 601 amostras (janela real de 630 s; a cadência do coletor externo foi 1,216 s em média):

| Métrica | Período estável, após 60 amostras |
|---|---:|
| RSS daemon | 8.004 MiB médio; mínimo = máximo = 8.004 MiB; crescimento 0 |
| CPU daemon (`ps`, média de vida) | 1,994% médio; 2,1% pico estável |
| FDs daemon | 10–12 no conjunto completo |
| RSS UI principal | 164,10 MiB médio; 164,04–164,15 MiB; variação final −104 KiB |
| CPU UI (`ps`, média de vida) | 0,076% médio; 0,4% pico estável |
| FDs UI | 17–46 incluindo startup; 45 estáveis |
| Fila de eventos IPC | 2–4 de 200 |
| OOM / OOM kill | 0 / 0 |

Não houve crescimento contínuo de RSS ou FDs, saturação de fila, erro IPC ou processo órfão. O pico de CPU de startup foi excluído da coluna estável. A primeira versão da medição encontrou um bug no `RuntimeOverhead` do relatório: o sampler e as consultas da UI compartilhavam o mesmo relógio de CPU e podiam produzir picos artificiais. O acumulador passou a ter relógio próprio e ganhou uma regressão de sessão curta na validação final.

O [TSV bruto](game-ready-measurement.tsv) fica versionado para auditoria. A fila exposta pela UI é o buffer IPC de eventos; coalescência e mutation queue permanecem métricas internas da telemetria do runtime e não são inventadas pelo painel.
