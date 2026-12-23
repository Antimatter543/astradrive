app-name = AstraDrive

## Shared

# Used to format sizes such as "1.5 GB".
decimal-separator = ,
account-removed = Conta { $email } desvinculada. Tudo no Google Drive dela permanece.
account-not-revoked = Não foi possível revogar o acesso do AstraDrive à conta Google ({ $details }). Para revogá-lo você mesmo, abra https://myaccount.google.com/permissions
account-added = Conta { $email } vinculada.
quota-used = { $used } de { $total } usados ({ $free } livres)
quota-used-unlimited = { $used } usados
auth-callback-success = Login concluído. Você pode fechar esta aba e voltar ao AstraDrive.
auth-callback-failure = O login não foi concluído. Volte ao AstraDrive e tente novamente.

# Folders created inside each account folder. Chosen once, on first use.
folder-my-drive = Meu Drive
folder-shared-drives = Drives compartilhados
sync-conflict-copy = Alterado aqui e no Google Drive; a sua versão foi mantida como { $path }
sync-moved-to = “{ $name }” foi salvo em { $folder }: a pasta dele não existe mais no Google Drive ou é somente leitura
notify-moved-title = “{ $name }” foi salvo em { $folder }
notify-moved-body = A pasta dele foi excluída do Google Drive ou você não pode mais gravar nela.
# Inserted in file names, e.g. "report (conflict copy 2026-10-23 14-30).pdf".
conflict-copy-label = cópia em conflito { $date }

status-up-to-date = Atualizado
status-checked-ago = { $minutes ->
    [0] verificado agora
    [one] verificado há 1 minuto
   *[other] verificado há { $minutes } minutos
}
status-starting = Iniciando…
status-offline = Sem conexão
status-offline-waiting = { $count ->
    [one] Sem conexão · 1 alteração será enviada ao reconectar
   *[other] Sem conexão · { $count } alterações serão enviadas ao reconectar
}
status-uploading = { $count ->
    [one] Enviando 1 alteração…
   *[other] Enviando { $count } alterações…
}
status-problem = Problema em { $email }: { $message }

status-attention = Requer sua atenção
status-downloading = Baixando arquivos offline
status-left = faltam { $size }
status-download-failed = { $count ->
    [one] 1 arquivo não pôde ser baixado para uso offline
   *[other] { $count } arquivos não puderam ser baixados para uso offline
}
notify-conflict-title = { $count ->
    [one] Um arquivo foi alterado em dois lugares
   *[other] { $count } arquivos foram alterados em dois lugares
}
notify-problem-title = Não foi possível sincronizar { $email }
notify-mount-failed-title = Não foi possível abrir a pasta do Google Drive de { $email }
notify-upload-failed-title = Ainda não foi possível enviar “{ $name }”
notify-change-undone-title = O Google Drive não aceitou uma alteração em “{ $name }”; ela foi desfeita
notify-background-title = O AstraDrive continua sincronizando
notify-background-body = Abra-o de novo pelos seus aplicativos para vê-lo. Para parar de sincronizar, escolha Sair no menu dele.

# strftime syntax: https://docs.rs/jiff/latest/jiff/fmt/strtime/
date-format = %d/%m/%Y %H:%M
trash-restored = “{ $name }” foi restaurado em { $location }.
trash-restored-unknown = “{ $name }” foi restaurado.
trash-location-unknown = uma pasta que você não acessa mais

stream-waiting = Aguardando conexão para enviar o que foi salvo aqui
stream-pending = { $count ->
    [one] 1 arquivo gravado antes ainda não estava no Google Drive; enviando.
   *[other] { $count } arquivos gravados antes ainda não estavam no Google Drive; enviando.
}

offline-complete = { $total }, neste computador
offline-progress = { $cached } de { $total } baixados
cache-usage = { $used } em uso, dos quais { $offline } disponíveis offline. Limite: { $limit } (arquivos offline não contam).
cache-cleared = { $freed } liberados. Os arquivos são baixados novamente ao serem abertos.

## CLI

cli-about = Sincronize suas contas do Google Drive com pastas locais.
cli-heading-usage = Uso:
cli-heading-commands = Comandos
cli-heading-arguments = Argumentos
cli-heading-options = Opções
cli-help = Mostrar ajuda
cli-version = Mostrar versão
cli-account-about = Gerenciar contas Google vinculadas
cli-account-list-about = Listar contas vinculadas
cli-account-remove-about = Desvincular uma conta (os arquivos locais são mantidos)
cli-account-remove-email = E-mail da conta a desvincular
cli-account-remove-force = Mesmo que arquivos alterados aqui ainda não estejam no Google Drive (eles ficam neste computador e são enviados se você adicionar a conta novamente)
cli-account-add-about = Vincular uma conta Google (abre o navegador para fazer login)
cli-account-status-about = Mostrar o uso de armazenamento das contas vinculadas
cli-account-status-email = Apenas esta conta (padrão: todas)
cli-account-add-open-url = Abra este endereço no navegador para fazer login:
cli-account-add-waiting = Aguardando o login…
cli-account-add-stream = Todo o Google Drive dela aparece em { $path } (os arquivos são baixados ao abrir) enquanto o AstraDrive estiver em execução: o aplicativo ou "astradrive daemon".
cli-account-list-empty = Nenhuma conta vinculada.
cli-config-about = Mostrar ou alterar configurações
cli-config-show-about = Mostrar as configurações atuais
cli-config-sync-root-about = Alterar a pasta que contém as contas sincronizadas
cli-config-sync-root-path = Nova pasta de sincronização
cli-sync-about = Verificar mudanças e enviar agora o que está aguardando
cli-account-email = E-mail da conta
cli-settings-sync-root = Pasta de sincronização: { $path }
cli-sync-root-changed = Pasta de sincronização alterada para { $path }.
cli-daemon-about = Manter as contas sincronizadas em primeiro plano, sem interface gráfica
cli-daemon-started = O AstraDrive está rodando e verifica o Google Drive a cada { $secs } segundos. Pressione Ctrl+C para parar.
cli-daemon-stopped = AstraDrive encerrado.
cli-status-about = Mostrar o que o AstraDrive está fazendo em segundo plano
cli-status-not-running = O AstraDrive não está rodando em segundo plano. Abra o aplicativo ou execute "astradrive daemon".
cli-sync-requested = O AstraDrive em segundo plano vai verificar agora.
cli-daemon-already-running = O AstraDrive já está rodando em segundo plano (o aplicativo na bandeja do sistema, ou outro "astradrive daemon").
cli-trash-about = Ver e restaurar itens da lixeira do Google Drive
cli-trash-list-about = Listar o que está na lixeira (guardado por 30 dias)
cli-trash-restore-about = Devolver um item para onde ele estava
cli-trash-item-id = Id do item, como mostrado por "trash list"
cli-trash-empty = A lixeira está vazia.
cli-trash-entry = { $name }  (em { $location })  [{ $id }]
cli-offline-about = Manter arquivos e pastas neste computador, para usá-los sem internet
cli-offline-add-about = Deixar um arquivo ou pasta disponível offline
cli-offline-remove-about = Deixar de manter um arquivo ou pasta offline (continua no Google Drive)
cli-offline-list-about = Listar o que está disponível offline
cli-offline-path = Caminho dentro da pasta de uma conta, ex.: ~/GoogleDrive/voce@gmail.com/Meu Drive/Docs
cli-offline-added = “{ $name }” será mantido neste computador. O download acontece em segundo plano.
cli-offline-removed = “{ $name }” não é mais mantido offline.
cli-offline-empty = Nada está disponível offline.
cli-offline-outside = { $path } não está dentro da pasta de uma conta vinculada.
cli-cache-about = Gerencia o espaço usado pelos arquivos baixados
cli-cache-show-about = Mostra quanto espaço o cache usa
cli-cache-clear-about = Remove o conteúdo baixado, exceto o que está disponível offline (nada muda no Google Drive)
cli-cache-limit-about = Define quanto espaço o cache pode usar (arquivos offline não contam)
cli-cache-size = Tamanho, ex.: 5G ou 500M
cli-cache-invalid-size = não é um tamanho: use ex.: 5G, 500M ou 1,5G
cli-cache-limit-set = O cache agora pode usar até { $limit }.

## GUI

gui-load-error-title = Não foi possível carregar as contas
gui-remove-account = Desvincular conta
gui-remove-confirm-title = Desvincular { $email }?
gui-remove-confirm-body = A pasta do Drive dela sairá deste computador; tudo o que está no Google Drive permanece. Nos outros computadores em que você usa o AstraDrive com esta conta, será preciso entrar de novo.
gui-cancel = Cancelar
gui-close = Fechar
gui-remove = Desvincular
gui-add-account = Adicionar conta
gui-add-waiting-title = Entrar com o Google
gui-add-waiting-body = Continue no navegador. Se ele não abriu, use o link abaixo.
gui-open-browser = Abrir página de login
gui-quota-loading = Verificando armazenamento…
gui-quota-error = Não foi possível verificar o armazenamento
gui-main-menu = Menu principal
gui-preferences = Preferências
gui-about = Sobre o AstraDrive
gui-quit = Sair
gui-about-comments = Seu Google Drive como uma pasta no Linux: os arquivos são baixados ao abrir, e os que você escolher funcionam offline.
gui-sync-group = Local
gui-open-folder = Abrir pasta
gui-sync-root = Pasta do Drive
gui-sync-root-change = Alterar…
gui-sync-root-note = Cada conta ganha a sua própria pasta dentro dela.
gui-background-group = Segundo plano
gui-autostart = Iniciar com a sessão
gui-autostart-subtitle = Fica na bandeja do sistema, sem abrir a janela
gui-autostart-failed = Não foi possível mudar o início com a sessão: { $details }
gui-host-elsewhere = Outro processo do AstraDrive (como "astradrive daemon") já está sincronizando em segundo plano.
tray-open = Abrir AstraDrive
tray-sync-now = Sincronizar agora
tray-quit = Sair
gui-notifications = Notificações
gui-notifications-subtitle = Avisar sobre conflitos e problemas na sincronização
gui-trash = Lixeira do Google Drive
gui-trash-subtitle = Restaurar itens apagados nos últimos 30 dias
gui-trash-empty-title = A lixeira está vazia
gui-trash-empty-description = Os itens apagados do Google Drive ficam aqui por 30 dias.
gui-trash-restore = Restaurar
gui-trash-entry = Em { $location }
gui-trash-entry-dated = Em { $location } · apagado em { $date }
gui-offline = Disponível offline
gui-offline-description = Mantidos por inteiro neste computador e atualizados. O resto é baixado quando você abre.
gui-offline-empty = Nada escolhido ainda
gui-offline-add-file = Adicionar arquivo…
gui-offline-add-folder = Adicionar pasta…
gui-offline-remove = Deixar de manter offline
gui-cache-group = Espaço neste computador
gui-cache-description = Os arquivos que você abre ficam guardados por um tempo, para abrir mais rápido da próxima vez.
gui-cache-usage = Espaço em Uso
gui-cache-calculating = Calculando…
gui-cache-limit = Limite
gui-cache-limit-subtitle = Acima dele, o conteúdo mais antigo é removido; arquivos offline não contam
gui-cache-clear = Liberar espaço
gui-cache-clear-subtitle = Remove as cópias baixadas; arquivos offline são mantidos
gui-cache-clear-action = Limpar
gui-cache-clear-title = Limpar o cache?
gui-cache-clear-body = O conteúdo baixado é removido deste computador, exceto os arquivos disponíveis offline. Nada muda no Google Drive; os arquivos são baixados novamente ao serem abertos.

gui-welcome-title = Seu Google Drive em uma pasta
gui-welcome-description = Navegue, abra e salve arquivos como se estivessem neste computador. Escolha o que fica disponível sem internet.
gui-welcome-action = Entrar com o Google
gui-open-web = Abrir na web
gui-account-menu = Menu da conta
gui-about-built-on = Baseado em
gui-offline-none = Escolha o que manter neste computador
gui-offline-everything = Tudo
gui-offline-count = { $count ->
    [one] 1 item
   *[other] { $count } itens
}
gui-offline-all = Manter todo o Meu Drive offline
gui-offline-all-subtitle = Arquivos novos são baixados assim que aparecem
gui-offline-all-on = Todo o Meu Drive já está incluído.
gui-offline-items = Arquivos e pastas

## Activity

gui-activity = Atividade
gui-activity-subtitle = O que foi enviado e alterado
activity-conflicts = { $count ->
    [one] 1 arquivo foi alterado em dois lugares: escolha o que manter
   *[other] { $count } arquivos foram alterados em dois lugares: escolha o que manter
}
activity-others = { $count ->
    [one] { $name } e mais 1
   *[other] { $name } e mais { $count }
}
activity-added = Enviado
activity-created = Criada
activity-edited = Alterações enviadas
activity-renamed = Renomeado
activity-moved = Movido
activity-deleted = Movido para a lixeira
activity-restored = Restaurado
activity-saved-elsewhere = Salvo aqui, pois a pasta dele não existe mais ou é somente leitura
activity-refused = Alteração desfeita: { $details }
activity-drive-added = Adicionado no Google Drive
activity-drive-edited = Alterado no Google Drive
activity-drive-renamed = Renomeado no Google Drive
activity-drive-moved = Movido no Google Drive
activity-drive-deleted = Apagado no Google Drive
activity-kept-mine = Alterado em dois lugares; você manteve a versão deste computador
activity-kept-drives = Alterado em dois lugares; você manteve a versão do Google Drive
activity-kept-both = Alterado em dois lugares; você manteve as duas
activity-today = Hoje
activity-yesterday = Ontem
# strftime syntax, as date-format.
day-format = %d/%m/%Y
time-format = %H:%M
gui-activity-decide = Escolha o que manter
gui-activity-decide-subtitle = Alterado aqui e no Google Drive · { $date }
gui-activity-uploading = A caminho do Google Drive
gui-activity-sent = { $sent } de { $size }
gui-activity-waiting = Aguardando · { $size }
gui-activity-failed = Ainda não foi possível enviar; tentando de novo · { $size }
gui-activity-empty-title = Nada ainda
gui-activity-empty-description = Os arquivos enviados deste computador e as alterações feitas em outros lugares aparecem aqui.
gui-conflict-resolve = Escolher…
gui-conflict-title = Alterado em dois lugares
gui-conflict-body = “{ $name }” foi alterado neste computador e também no Google Drive. As duas versões estão seguras.
gui-conflict-mine = Versão deste computador
gui-conflict-drives = Versão do Google Drive
gui-conflict-version = { $date } · { $size }
gui-conflict-open = Abrir
gui-conflict-keep = Manter esta
gui-conflict-both = Manter as duas
gui-conflict-note = A versão que você não mantiver ainda fica no Google Drive por 30 dias: na lixeira ou no histórico de versões do arquivo.
gui-conflict-read-only = Você não pode alterar este arquivo, então a sua versão continua sendo uma cópia.
gui-conflict-done = “{ $name }”: pronto.
cli-activity-about = Mostrar o que foi enviado e alterado há pouco, e os arquivos alterados em dois lugares
cli-activity-resolve-about = Escolher qual versão manter de um arquivo alterado em dois lugares
cli-activity-id = O número dele, como mostrado por "activity show"
cli-activity-show-about = Listar, dos mais recentes aos mais antigos
cli-activity-keep = mine (a versão deste computador), drive (a do Google Drive) ou both (as duas)
cli-activity-empty = Nada ainda.
cli-activity-unknown = Não há um arquivo assim a decidir: { $id }
cli-activity-conflict = [{ $id }] { $name }  alterado aqui ({ $mine }) e no Google Drive ({ $drives })
error-changed-again = O arquivo acabou de ser alterado de novo. Veja as duas versões mais uma vez e escolha.

## Errors

error-account-not-found = Nenhuma conta com o e-mail { $email }.
error-invalid-email = Endereço de e-mail inválido: { $email }
error-storage = Não foi possível acessar os dados armazenados: { $details }
error-no-config-dir = Não foi possível determinar o diretório de configuração ($HOME está definido?).
error-missing-credentials = Não há credenciais salvas para { $email }. Adicione a conta novamente.
error-sign-in-expired = O Google pede que { $email } entre novamente: adicione a conta de novo no AstraDrive. Nada do que aguarda envio se perde.
error-auth = Falha no login: { $details }
error-credentials = Não foi possível acessar o chaveiro do sistema: { $details }
error-drive = Falha na requisição ao Google Drive: { $details }
error-oauth-client-missing = O cliente OAuth do Google não está configurado. Salve o arquivo JSON baixado do Google Cloud Console como { $path }, ou defina { $id_var } e { $secret_var }.
error-oauth-client-unreadable = Não foi possível ler o arquivo do cliente OAuth { $path }: { $details }
error-invalid-sync-root = A pasta de sincronização precisa ser um caminho absoluto: { $path }
error-dbus = Não foi possível usar o barramento da sessão (D-Bus): { $details }
error-mount = Não foi possível mostrar o Google Drive em { $path }: { $details }
error-pending-uploads = { $count ->
    [one] 1 alteração feita aqui ainda não está no Google Drive. Tente de novo depois que ela for enviada.
   *[other] { $count } alterações feitas aqui ainda não estão no Google Drive. Tente de novo depois que forem enviadas.
}
error-mount-not-empty = A pasta { $path } não está vazia, então o Google Drive não pode ser mostrado nela. Mova o conteúdo dela para outro lugar.
