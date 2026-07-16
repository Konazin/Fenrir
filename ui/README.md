# Fenrir QA Console

Interface desktop mínima e separada do daemon. O WebView nunca lê `/proc`, acessa cgroups ou calcula política; toda informação e ação passa pelo protocolo `FENRIR_IPC_V1` no socket privado do usuário.

## Executar

```bash
# terminal 1, na raiz do repositório
cargo run -- daemon

# terminal 2 (o wrapper Tauri atual requer Rust 1.88+)
cd ui
npm install
npm run tauri dev
```

O daemon cria `$XDG_RUNTIME_DIR/fenrir/fenrir.sock` (diretório `0700`, socket `0600`). Sem `XDG_RUNTIME_DIR` seguro, usa `/tmp/fenrir-UID`. A janela não oferece socket/path customizado.

Validação do frontend:

```bash
npm run lint
npm test
npm run build
```

## Fluxo manual seguro

Use somente um processo descartável criado para o teste — nunca o shell atual, PID 1, processos de outro usuário ou workloads importantes. No Dashboard, selecione-o e escolha Safe (Observe), Balanced (Simulate) ou Experimental. Experimental exige todos os opt-ins existentes e a frase `INICIAR EXPERIMENTAL PID`; `memory.low` continua manual, usa um primeiro passo de no máximo 256 MiB e exige a confirmação vinculada à sessão. Restaure o valor original e encerre a sessão para verificar rollback e relatório. Confirme as três telas em 1366×768.

Fechar a janela esconde a interface na bandeja quando AppIndicator/tray estiver disponível. O menu permite abrir, ocultar, parar a sessão, restaurar `memory.low`, encerrar apenas a interface ou solicitar saída completa com rollback confirmado. No Linux, “Abrir Fenrir” no menu é o caminho portátil; o evento de clique direto depende do desktop. As preferências em Diagnósticos são explícitas e podem habilitar apenas o daemon, a UI visível, a UI oculta ou o modo de alertas no login.

## Limitações deliberadas

- Linux/Unix somente; sem fallback TCP e sem Electron.
- Uma única execução gerenciada por daemon.
- Polling visual de 1 s ativa, 5 s minimizada e 10 s oculta; Critical/Emergency limita a espera a 2 s.
- Gráficos são desmontados e históricos/eventos visuais são descartados quando a janela deixa de estar visível. Ao reabrir, a UI parte do snapshot atual e do histórico recente limitado pelo backend.
- Log da UI é limitado e não acumula enquanto invisível; exportação de eventos é um download local do WebView.
- Diagnóstico é sanitizado e gravado pelo daemon em arquivo privado escolhido pelo próprio backend.
- O único controle experimental de memória é `memory.low`; não existem `memory.high`, `memory.max`, freeze, kill ou shell arbitrário.
- O bundle Linux suportado neste marco é Debian (`.deb`) e exige as dependências WebKitGTK da plataforma; o build Vite pode ser validado de forma independente.
- A ausência de tray não impede a inicialização: o diagnóstico informa o fallback e fechar mantém o daemon ao encerrar somente o WebView.

## Empacotamento

```bash
RUSTUP_TOOLCHAIN=1.88.0 npm run tauri build
```

O artefato é gravado em `src-tauri/target/release/bundle/deb/Fenrir Game Session Console_0.1.0_amd64.deb`. O pacote contém nome, descrição, desktop entry e ícones gerados a partir de `app-icon.svg`. O binário `fenrir`/serviço é instalado separadamente; a UI não eleva privilégios nem inicia o daemon implicitamente.

## Evidência visual (1366×768)

- [Dashboard](screenshots/dashboard-1366x768.png)
- [Sessão e memory.low](screenshots/session-memory-low-1366x768.png)
- [Diagnósticos](screenshots/diagnostics-1366x768.png)

O modo `?demo=1` existe somente durante `vite dev` para gerar screenshots determinísticas; builds de produção não o carregam.
